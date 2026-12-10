//! Out-of-process crash-isolated wrapper around [`ExternalPluginHost`].
//!
//! Spawns a dedicated worker child process (`klangd --dsp-worker <socket_path>`) per plugin
//! instance (and a short-lived worker for parameter inspection) over a private Unix domain
//! socket. If a third-party native CLAP/LV2 binary segfaults, aborts, or hangs, only the
//! worker dies: [`IsolatedAudioProcessor`] detects EOF or read timeout, leaves the caller's
//! dry audio untouched, and returns `false` so [`klang_dsp::ExternalPluginBridge`] bypasses
//! the slot without crashing `klangd`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use klang_dsp::{
    ExternalAudioProcessor, ExternalParamDescriptor, ExternalPluginDescriptor, ExternalPluginError,
    ExternalPluginFormat, ExternalPluginHost, ExternalPluginState, discover_external_dsp_plugins,
};
use tracing::warn;

use crate::NativePluginHost;

const OP_INSPECT: u8 = 1;
const OP_INIT: u8 = 2;
const OP_PROCESS: u8 = 3;
const OP_SET_PARAM: u8 = 4;
const OP_RESET: u8 = 5;
const OP_PREPARE: u8 = 6;
const OP_SHUTDOWN: u8 = 7;

const STATUS_OK: u8 = 0;
const STATUS_NOT_FOUND: u8 = 1;
const STATUS_INVALID_ID: u8 = 2;
const STATUS_LOAD_FAILED: u8 = 3;
const STATUS_HOST_UNAVAILABLE: u8 = 4;

const FORMAT_CLAP: u8 = 0;
const FORMAT_LV2: u8 = 1;

const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PROCESS_TIMEOUT: Duration = Duration::from_millis(20);
const MAX_IPC_STRING_BYTES: usize = 4 * 1024 * 1024;
const MAX_IPC_PARAMS: usize = 8192;
const MAX_IPC_FRAMES: usize = 65_536;

static NEXT_WORKER_SEQ: AtomicU64 = AtomicU64::new(1);

/// Out-of-process crash-isolated [`ExternalPluginHost`].
///
/// Discovery runs in-process in pure Rust (never loading untrusted shared libraries).
/// Parameter inspection and live audio processing run in isolated worker subprocesses.
#[derive(Debug, Clone)]
pub struct IsolatedPluginHost {
    worker_exe: PathBuf,
    worker_prefix_args: Vec<String>,
    worker_env: Vec<(String, String)>,
    control_timeout: Duration,
    process_timeout: Duration,
}

impl IsolatedPluginHost {
    /// Creates an [`IsolatedPluginHost`] that spawns the current executable with `--dsp-worker`.
    ///
    /// # Errors
    /// Returns [`io::Error`] if `std::env::current_exe()` cannot be resolved.
    pub fn current_exe() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        Ok(Self::new(exe, vec!["--dsp-worker".to_owned()]))
    }

    /// Creates an [`IsolatedPluginHost`] invoking `worker_exe` with `worker_prefix_args`
    /// followed by the temporary Unix socket path.
    pub fn new(worker_exe: PathBuf, worker_prefix_args: Vec<String>) -> Self {
        Self {
            worker_exe,
            worker_prefix_args,
            worker_env: Vec::new(),
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
            process_timeout: DEFAULT_PROCESS_TIMEOUT,
        }
    }

    /// Overrides the per-block RT IPC read timeout (default 20 ms).
    #[must_use]
    pub const fn with_process_timeout(mut self, timeout: Duration) -> Self {
        self.process_timeout = timeout;
        self
    }

    /// Overrides the control/setup IPC timeout (default 5 s).
    #[must_use]
    pub const fn with_control_timeout(mut self, timeout: Duration) -> Self {
        self.control_timeout = timeout;
        self
    }

    #[cfg(test)]
    #[must_use]
    fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.worker_env.push((key.into(), value.into()));
        self
    }

    fn spawn_worker(&self) -> Result<(Child, UnixStream), ExternalPluginError> {
        let sock_path = unique_worker_socket_path().map_err(|err| {
            ExternalPluginError::HostUnavailable(format!(
                "cannot prepare a private dsp worker socket dir: {err}"
            ))
        })?;
        drop(fs::remove_file(&sock_path));
        let listener = UnixListener::bind(&sock_path).map_err(|err| {
            ExternalPluginError::HostUnavailable(format!(
                "failed to bind dsp worker socket {}: {err}",
                sock_path.display()
            ))
        })?;
        drop(fs::set_permissions(
            &sock_path,
            fs::Permissions::from_mode(0o600),
        ));
        listener.set_nonblocking(true).map_err(|err| {
            drop(fs::remove_file(&sock_path));
            ExternalPluginError::HostUnavailable(format!(
                "failed to configure dsp worker listener: {err}"
            ))
        })?;

        let mut cmd = Command::new(&self.worker_exe);
        cmd.args(&self.worker_prefix_args)
            .arg(&sock_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        for (k, v) in &self.worker_env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|err| {
            drop(fs::remove_file(&sock_path));
            ExternalPluginError::HostUnavailable(format!(
                "failed to spawn dsp worker {}: {err}",
                self.worker_exe.display()
            ))
        })?;

        let deadline = std::time::Instant::now() + self.control_timeout;
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if let Ok(Some(status)) = child.try_wait() {
                        drop(fs::remove_file(&sock_path));
                        return Err(ExternalPluginError::LoadFailed(format!(
                            "dsp worker exited before connecting ({status})"
                        )));
                    }
                    if std::time::Instant::now() >= deadline {
                        drop(child.kill());
                        drop(child.wait());
                        drop(fs::remove_file(&sock_path));
                        return Err(ExternalPluginError::HostUnavailable(
                            "timed out waiting for dsp worker to connect".to_owned(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(err) => {
                    drop(child.kill());
                    drop(child.wait());
                    drop(fs::remove_file(&sock_path));
                    return Err(ExternalPluginError::HostUnavailable(format!(
                        "failed to accept dsp worker connection: {err}"
                    )));
                }
            }
        };

        // Unlink the socket immediately once connected so no stale path remains.
        drop(fs::remove_file(&sock_path));
        stream.set_nonblocking(false).map_err(|err| {
            drop(child.kill());
            drop(child.wait());
            ExternalPluginError::HostUnavailable(format!(
                "failed to set dsp worker socket blocking: {err}"
            ))
        })?;
        drop(stream.set_read_timeout(Some(self.control_timeout)));
        drop(stream.set_write_timeout(Some(self.control_timeout)));
        Ok((child, stream))
    }
}

impl ExternalPluginHost for IsolatedPluginHost {
    fn discover(&self) -> Vec<ExternalPluginDescriptor> {
        discover_external_dsp_plugins()
    }

    fn inspect_params(
        &self,
        format: ExternalPluginFormat,
        plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
        if plugin_id.is_empty() || plugin_id.contains('\0') {
            return Err(ExternalPluginError::InvalidId(format!(
                "invalid plugin id {plugin_id:?}"
            )));
        }
        let (mut child, mut stream) = self.spawn_worker()?;
        let res = (|| -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
            let mut req = Vec::with_capacity(6 + plugin_id.len());
            req.push(OP_INSPECT);
            req.push(encode_format(format));
            push_str(&mut req, plugin_id)?;
            stream
                .write_all(&req)
                .map_err(|err| ExternalPluginError::LoadFailed(format!("worker write: {err}")))?;

            let status = read_u8(&mut stream)
                .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
            if status != STATUS_OK {
                let msg = read_string(&mut stream).unwrap_or_else(|_| "worker error".to_owned());
                return Err(decode_status_err(status, msg));
            }
            let count = usize::try_from(
                read_u32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?,
            )
            .unwrap_or(0)
            .min(MAX_IPC_PARAMS);
            let mut params = Vec::with_capacity(count);
            for _ in 0..count {
                let id = read_string(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let name = read_string(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let min = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let max = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let default = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let current = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let flags = read_u8(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                let unit_raw = read_string(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err, &mut child))?;
                params.push(ExternalParamDescriptor {
                    id,
                    name,
                    min,
                    max,
                    default,
                    current,
                    is_toggle: (flags & 1) != 0,
                    is_stepped: (flags & 2) != 0,
                    unit: (!unit_raw.is_empty()).then_some(unit_raw),
                });
            }
            drop(stream.write_all(&[OP_SHUTDOWN]));
            Ok(params)
        })();

        drop(stream);
        reap_child(&mut child);
        res
    }

    fn instantiate(
        &self,
        state: &ExternalPluginState,
        sample_rate_hz: f32,
        max_block_size: usize,
    ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError> {
        if state.plugin_id.is_empty() || state.plugin_id.contains('\0') {
            return Err(ExternalPluginError::InvalidId(format!(
                "invalid plugin id {:?}",
                state.plugin_id
            )));
        }
        let max_block = max_block_size.clamp(1, MAX_IPC_FRAMES);
        let (mut child, mut stream) = self.spawn_worker()?;

        let init_res = (|| -> Result<usize, ExternalPluginError> {
            let mut req = Vec::with_capacity(64 + state.plugin_id.len());
            req.push(OP_INIT);
            req.push(encode_format(state.format));
            req.extend_from_slice(&sample_rate_hz.to_le_bytes());
            let max_block_u32 = u32::try_from(max_block).unwrap_or(4096);
            req.extend_from_slice(&max_block_u32.to_le_bytes());
            push_str(&mut req, &state.plugin_id)?;
            push_str(&mut req, state.state_blob_b64.as_deref().unwrap_or(""))?;
            let param_count = u32::try_from(state.parameters.len()).unwrap_or(0);
            req.extend_from_slice(&param_count.to_le_bytes());
            for (k, v) in &state.parameters {
                push_str(&mut req, k)?;
                req.extend_from_slice(&v.to_le_bytes());
            }
            stream.write_all(&req).map_err(|err| {
                ExternalPluginError::LoadFailed(format!("worker init write: {err}"))
            })?;

            let status = read_u8(&mut stream)
                .map_err(|err| worker_crashed_err("instantiate", &err, &mut child))?;
            if status != STATUS_OK {
                let msg =
                    read_string(&mut stream).unwrap_or_else(|_| "worker init failed".to_owned());
                return Err(decode_status_err(status, msg));
            }
            let latency = read_u32(&mut stream)
                .map_err(|err| worker_crashed_err("instantiate", &err, &mut child))?;
            Ok(usize::try_from(latency).unwrap_or(0))
        })();

        let latency_samples = match init_res {
            Ok(lat) => lat,
            Err(err) => {
                drop(stream);
                reap_child(&mut child);
                return Err(err);
            }
        };

        drop(stream.set_read_timeout(Some(self.process_timeout)));
        drop(stream.set_write_timeout(Some(self.process_timeout)));

        let tx_cap = 5 + max_block * 8;
        let rx_cap = 1 + max_block * 8;
        Ok(Box::new(IsolatedAudioProcessor {
            plugin_id: state.plugin_id.clone(),
            child,
            stream,
            max_block,
            latency_samples,
            faulted: false,
            tx_buf: vec![0_u8; tx_cap],
            rx_buf: vec![0_u8; rx_cap],
            param_buf: vec![0_u8; 256],
        }))
    }
}

/// RT-safe proxy processor communicating with an isolated worker process over a Unix socket.
struct IsolatedAudioProcessor {
    plugin_id: String,
    child: Child,
    stream: UnixStream,
    max_block: usize,
    latency_samples: usize,
    faulted: bool,
    tx_buf: Vec<u8>,
    rx_buf: Vec<u8>,
    param_buf: Vec<u8>,
}

impl fmt::Debug for IsolatedAudioProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IsolatedAudioProcessor")
            .field("plugin_id", &self.plugin_id)
            .field("latency_samples", &self.latency_samples)
            .field("faulted", &self.faulted)
            .finish_non_exhaustive()
    }
}

impl Drop for IsolatedAudioProcessor {
    fn drop(&mut self) {
        drop(self.stream.write_all(&[OP_SHUTDOWN]));
        reap_child(&mut self.child);
    }
}

impl ExternalAudioProcessor for IsolatedAudioProcessor {
    fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize) {
        if self.faulted {
            return;
        }
        let next_block = max_block_size.clamp(1, MAX_IPC_FRAMES);
        if next_block > self.max_block {
            self.max_block = next_block;
            self.tx_buf.resize(5 + next_block * 8, 0);
            self.rx_buf.resize(1 + next_block * 8, 0);
        }
        let mut req = [0_u8; 9];
        req[0] = OP_PREPARE;
        req[1..5].copy_from_slice(&sample_rate_hz.to_le_bytes());
        req[5..9].copy_from_slice(&u32::try_from(next_block).unwrap_or(4096).to_le_bytes());
        if self.stream.write_all(&req).is_err() {
            self.faulted = true;
            return;
        }
        let mut resp = [0_u8; 5];
        if self.stream.read_exact(&mut resp).is_err() || resp[0] != 1 {
            self.faulted = true;
            return;
        }
        let lat = u32::from_le_bytes([resp[1], resp[2], resp[3], resp[4]]);
        self.latency_samples = usize::try_from(lat).unwrap_or(0);
    }

    fn reset(&mut self) {
        if self.faulted {
            return;
        }
        if self.stream.write_all(&[OP_RESET]).is_err() {
            self.faulted = true;
            return;
        }
        let mut ack = [0_u8; 1];
        if self.stream.read_exact(&mut ack).is_err() || ack[0] != 1 {
            self.faulted = true;
        }
    }

    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        if self.faulted {
            return false;
        }
        let total_frames = left.len().min(right.len());
        if total_frames == 0 {
            return true;
        }
        let mut offset = 0;
        while offset < total_frames {
            let chunk = (total_frames - offset).min(self.max_block);
            let Some(l_slice) = left.get_mut(offset..offset + chunk) else {
                self.faulted = true;
                return false;
            };
            let Some(r_slice) = right.get_mut(offset..offset + chunk) else {
                self.faulted = true;
                return false;
            };
            let tx_len = 5 + chunk * 8;
            let rx_len = 1 + chunk * 8;
            let (Some(tx), Some(rx)) =
                (self.tx_buf.get_mut(..tx_len), self.rx_buf.get_mut(..rx_len))
            else {
                self.faulted = true;
                return false;
            };

            let Some(op_byte) = tx.first_mut() else {
                self.faulted = true;
                return false;
            };
            *op_byte = OP_PROCESS;
            let chunk_u32 = u32::try_from(chunk).unwrap_or(0);
            if let Some(hdr) = tx.get_mut(1..5) {
                hdr.copy_from_slice(&chunk_u32.to_le_bytes());
            }
            let mut pos = 5;
            for &s in &*l_slice {
                if let Some(dst) = tx.get_mut(pos..pos + 4) {
                    dst.copy_from_slice(&s.to_le_bytes());
                }
                pos += 4;
            }
            for &s in &*r_slice {
                if let Some(dst) = tx.get_mut(pos..pos + 4) {
                    dst.copy_from_slice(&s.to_le_bytes());
                }
                pos += 4;
            }

            if self.stream.write_all(tx).is_err() || self.stream.read_exact(rx).is_err() {
                self.faulted = true;
                return false;
            }
            if rx.first().copied() != Some(1) {
                self.faulted = true;
                return false;
            }

            let mut rpos = 1;
            for s in &mut *l_slice {
                if let Some(bytes) = rx.get(rpos..rpos + 4)
                    && let Ok(arr) = <[u8; 4]>::try_from(bytes)
                {
                    *s = f32::from_le_bytes(arr);
                }
                rpos += 4;
            }
            for s in &mut *r_slice {
                if let Some(bytes) = rx.get(rpos..rpos + 4)
                    && let Ok(arr) = <[u8; 4]>::try_from(bytes)
                {
                    *s = f32::from_le_bytes(arr);
                }
                rpos += 4;
            }
            offset += chunk;
        }
        true
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if self.faulted {
            return false;
        }
        let id_bytes = id.as_bytes();
        let needed = 1 + 4 + id_bytes.len() + 4;
        if needed > self.param_buf.len() {
            return false;
        }
        let Some(buf) = self.param_buf.get_mut(..needed) else {
            return false;
        };
        let Some(op_byte) = buf.first_mut() else {
            return false;
        };
        *op_byte = OP_SET_PARAM;
        let len_u32 = u32::try_from(id_bytes.len()).unwrap_or(0);
        if let Some(hdr) = buf.get_mut(1..5) {
            hdr.copy_from_slice(&len_u32.to_le_bytes());
        }
        if let Some(id_dst) = buf.get_mut(5..5 + id_bytes.len()) {
            id_dst.copy_from_slice(id_bytes);
        }
        if let Some(val_dst) = buf.get_mut(5 + id_bytes.len()..needed) {
            val_dst.copy_from_slice(&value.to_le_bytes());
        }
        if self.stream.write_all(buf).is_err() {
            self.faulted = true;
            return false;
        }
        let mut ack = [0_u8; 1];
        if self.stream.read_exact(&mut ack).is_err() {
            self.faulted = true;
            return false;
        }
        ack[0] == 1
    }

    fn latency_samples(&self) -> usize {
        self.latency_samples
    }
}

/// Entry point for the out-of-process DSP worker (`klangd --dsp-worker <socket_path>`).
///
/// Connects to the parent `klangd` process at `socket_path` and serves native CLAP/LV2
/// operations until shutdown or EOF.
///
/// # Errors
/// Returns a diagnostic message if connecting to `socket_path` fails.
pub fn run_dsp_worker(socket_path: &Path) -> Result<(), String> {
    let host = NativePluginHost::new();
    run_dsp_worker_with_host(socket_path, &host)
}

/// Generic worker loop parameterized over `host` (used by `run_dsp_worker` and tests).
///
/// # Errors
/// Returns a diagnostic message if connecting to `socket_path` fails.
pub fn run_dsp_worker_with_host(
    socket_path: &Path,
    host: &dyn ExternalPluginHost,
) -> Result<(), String> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| {
        format!(
            "failed to connect to dsp worker socket {}: {err}",
            socket_path.display()
        )
    })?;

    let Ok(op) = read_u8(&mut stream) else {
        return Ok(());
    };
    match op {
        OP_INSPECT => {
            serve_inspect(&mut stream, host);
            Ok(())
        }
        OP_INIT => {
            serve_processor(&mut stream, host);
            Ok(())
        }
        OP_SHUTDOWN => Ok(()),
        other => {
            warn!(op = other, "unknown initial dsp worker opcode");
            Ok(())
        }
    }
}

fn serve_inspect(stream: &mut UnixStream, host: &dyn ExternalPluginHost) {
    let Ok(fmt_byte) = read_u8(stream) else {
        return;
    };
    let Some(format) = decode_format(fmt_byte) else {
        write_error_response(stream, STATUS_INVALID_ID, "unknown plugin format");
        return;
    };
    let Ok(plugin_id) = read_string(stream) else {
        return;
    };

    match host.inspect_params(format, &plugin_id) {
        Ok(params) => {
            let mut out = Vec::with_capacity(64 + params.len() * 48);
            out.push(STATUS_OK);
            let count = u32::try_from(params.len()).unwrap_or(0);
            out.extend_from_slice(&count.to_le_bytes());
            for p in &params {
                if push_str(&mut out, &p.id).is_err() || push_str(&mut out, &p.name).is_err() {
                    return;
                }
                out.extend_from_slice(&p.min.to_le_bytes());
                out.extend_from_slice(&p.max.to_le_bytes());
                out.extend_from_slice(&p.default.to_le_bytes());
                out.extend_from_slice(&p.current.to_le_bytes());
                let flags = u8::from(p.is_toggle) | (u8::from(p.is_stepped) << 1);
                out.push(flags);
                if push_str(&mut out, p.unit.as_deref().unwrap_or("")).is_err() {
                    return;
                }
            }
            drop(stream.write_all(&out));
        }
        Err(err) => {
            write_error_response(stream, encode_status_err(&err), &err.to_string());
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential binary IPC message loop for the isolated DSP worker"
)]
fn serve_processor(stream: &mut UnixStream, host: &dyn ExternalPluginHost) {
    let Ok(fmt_byte) = read_u8(stream) else {
        return;
    };
    let Some(format) = decode_format(fmt_byte) else {
        write_error_response(stream, STATUS_INVALID_ID, "unknown plugin format");
        return;
    };
    let Ok(sample_rate_hz) = read_f32(stream) else {
        return;
    };
    let Ok(max_block_u32) = read_u32(stream) else {
        return;
    };
    let mut max_block = usize::try_from(max_block_u32)
        .unwrap_or(512)
        .clamp(1, MAX_IPC_FRAMES);
    let Ok(plugin_id) = read_string(stream) else {
        return;
    };
    let Ok(blob_raw) = read_string(stream) else {
        return;
    };
    let Ok(param_count) = read_u32(stream) else {
        return;
    };
    let mut parameters = BTreeMap::new();
    for _ in 0..usize::try_from(param_count)
        .unwrap_or(0)
        .min(MAX_IPC_PARAMS)
    {
        let Ok(k) = read_string(stream) else {
            return;
        };
        let Ok(v) = read_f32(stream) else {
            return;
        };
        parameters.insert(k, v);
    }

    let state = ExternalPluginState {
        plugin_id,
        format,
        parameters,
        state_blob_b64: (!blob_raw.is_empty()).then_some(blob_raw),
    };

    let mut proc = match host.instantiate(&state, sample_rate_hz, max_block) {
        Ok(p) => p,
        Err(err) => {
            write_error_response(stream, encode_status_err(&err), &err.to_string());
            return;
        }
    };

    let mut init_resp = [0_u8; 5];
    init_resp[0] = STATUS_OK;
    init_resp[1..5].copy_from_slice(
        &u32::try_from(proc.latency_samples())
            .unwrap_or(0)
            .to_le_bytes(),
    );
    if stream.write_all(&init_resp).is_err() {
        return;
    }

    let mut left = vec![0.0_f32; max_block];
    let mut right = vec![0.0_f32; max_block];
    let mut raw_buf = vec![0_u8; max_block * 8];
    let mut out_buf = vec![0_u8; 1 + max_block * 8];

    while let Ok(op) = read_u8(stream) {
        match op {
            OP_PROCESS => {
                let Ok(frames_u32) = read_u32(stream) else {
                    break;
                };
                let frames = usize::try_from(frames_u32).unwrap_or(0);
                if frames == 0 || frames > max_block {
                    drop(stream.write_all(&[0]));
                    break;
                }
                let byte_len = frames * 8;
                let (Some(raw), Some(out), Some(l_buf), Some(r_buf)) = (
                    raw_buf.get_mut(..byte_len),
                    out_buf.get_mut(..1 + byte_len),
                    left.get_mut(..frames),
                    right.get_mut(..frames),
                ) else {
                    break;
                };
                if stream.read_exact(raw).is_err() {
                    break;
                }
                let mut pos = 0;
                for s in &mut *l_buf {
                    if let Some(bytes) = raw.get(pos..pos + 4)
                        && let Ok(arr) = <[u8; 4]>::try_from(bytes)
                    {
                        *s = f32::from_le_bytes(arr);
                    }
                    pos += 4;
                }
                for s in &mut *r_buf {
                    if let Some(bytes) = raw.get(pos..pos + 4)
                        && let Ok(arr) = <[u8; 4]>::try_from(bytes)
                    {
                        *s = f32::from_le_bytes(arr);
                    }
                    pos += 4;
                }

                let ok = proc.process_stereo(l_buf, r_buf);
                if let Some(first) = out.first_mut() {
                    *first = u8::from(ok);
                }
                let mut opos = 1;
                for &s in &*l_buf {
                    if let Some(dst) = out.get_mut(opos..opos + 4) {
                        dst.copy_from_slice(&s.to_le_bytes());
                    }
                    opos += 4;
                }
                for &s in &*r_buf {
                    if let Some(dst) = out.get_mut(opos..opos + 4) {
                        dst.copy_from_slice(&s.to_le_bytes());
                    }
                    opos += 4;
                }
                if stream.write_all(out).is_err() {
                    break;
                }
            }
            OP_SET_PARAM => {
                let Ok(id) = read_string(stream) else {
                    break;
                };
                let Ok(val) = read_f32(stream) else {
                    break;
                };
                let ok = proc.set_parameter(&id, val);
                if stream.write_all(&[u8::from(ok)]).is_err() {
                    break;
                }
            }
            OP_RESET => {
                proc.reset();
                if stream.write_all(&[1]).is_err() {
                    break;
                }
            }
            OP_PREPARE => {
                let Ok(sr) = read_f32(stream) else {
                    break;
                };
                let Ok(mb_u32) = read_u32(stream) else {
                    break;
                };
                let mb = usize::try_from(mb_u32)
                    .unwrap_or(512)
                    .clamp(1, MAX_IPC_FRAMES);
                if mb > max_block {
                    max_block = mb;
                    left.resize(max_block, 0.0);
                    right.resize(max_block, 0.0);
                    raw_buf.resize(max_block * 8, 0);
                    out_buf.resize(1 + max_block * 8, 0);
                }
                proc.prepare(sr, mb);
                let mut resp = [0_u8; 5];
                resp[0] = 1;
                resp[1..5].copy_from_slice(
                    &u32::try_from(proc.latency_samples())
                        .unwrap_or(0)
                        .to_le_bytes(),
                );
                if stream.write_all(&resp).is_err() {
                    break;
                }
            }
            OP_SHUTDOWN => break,
            other => {
                warn!(op = other, "unknown dsp worker opcode");
                break;
            }
        }
    }
}

/// A fresh socket path in [`worker_socket_dir`].
fn unique_worker_socket_path() -> io::Result<PathBuf> {
    let dir = worker_socket_dir()?;
    let pid = std::process::id();
    let seq = NEXT_WORKER_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(dir.join(format!("dsp-worker-{pid}-{seq}.sock")))
}

/// Private directory for worker sockets: `$XDG_RUNTIME_DIR/klang-dsp` (the runtime dir is
/// already per-user), or `<tmp>/klang-dsp-<uid>` when it is unset. Whoever can write to this
/// directory can replace a worker socket and sit between `klangd` and its plugin, so it must
/// be ours alone (see [`ensure_private_dir`]).
fn worker_socket_dir() -> io::Result<PathBuf> {
    let uid = fs::metadata("/proc/self")?.uid();
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(runtime) => PathBuf::from(runtime).join("klang-dsp"),
        None => std::env::temp_dir().join(format!("klang-dsp-{uid}")),
    };
    ensure_private_dir(&dir, uid)?;
    Ok(dir)
}

/// Creates `dir` with mode 0700, or accepts it only if it is a real directory (not a symlink)
/// owned by `uid` with no group or other access. Another local user pre-creating the path in a
/// shared `/tmp` is refused rather than trusted or repaired.
fn ensure_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(dir)?;
    let mode = meta.mode() & 0o777;
    let problem = if !meta.file_type().is_dir() {
        Some("is a symlink or not a directory".to_owned())
    } else if meta.uid() != uid {
        Some(format!("is owned by uid {}, not {uid}", meta.uid()))
    } else if mode & 0o077 != 0 {
        Some(format!("has mode {mode:o}; it must be 700"))
    } else {
        None
    };
    problem.map_or(Ok(()), |problem| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to use {}: it {problem}", dir.display()),
        ))
    })
}

fn reap_child(child: &mut Child) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    drop(child.kill());
    drop(child.wait());
}

const fn encode_format(format: ExternalPluginFormat) -> u8 {
    match format {
        ExternalPluginFormat::Clap => FORMAT_CLAP,
        ExternalPluginFormat::Lv2 => FORMAT_LV2,
    }
}

const fn decode_format(raw: u8) -> Option<ExternalPluginFormat> {
    match raw {
        FORMAT_CLAP => Some(ExternalPluginFormat::Clap),
        FORMAT_LV2 => Some(ExternalPluginFormat::Lv2),
        _ => None,
    }
}

const fn encode_status_err(err: &ExternalPluginError) -> u8 {
    match err {
        ExternalPluginError::NotFound(_) => STATUS_NOT_FOUND,
        ExternalPluginError::InvalidId(_) => STATUS_INVALID_ID,
        ExternalPluginError::LoadFailed(_) => STATUS_LOAD_FAILED,
        ExternalPluginError::HostUnavailable(_) => STATUS_HOST_UNAVAILABLE,
    }
}

fn decode_status_err(status: u8, msg: String) -> ExternalPluginError {
    match status {
        STATUS_NOT_FOUND => ExternalPluginError::NotFound(msg),
        STATUS_INVALID_ID => ExternalPluginError::InvalidId(msg),
        STATUS_HOST_UNAVAILABLE => ExternalPluginError::HostUnavailable(msg),
        _ => ExternalPluginError::LoadFailed(msg),
    }
}

fn worker_crashed_err(op: &str, err: &io::Error, child: &mut Child) -> ExternalPluginError {
    let status = child
        .try_wait()
        .ok()
        .flatten()
        .map_or_default(|s| format!(" ({s})"));
    ExternalPluginError::LoadFailed(format!("dsp worker failed during {op}{status}: {err}"))
}

fn write_error_response(stream: &mut UnixStream, status: u8, msg: &str) {
    let mut buf = Vec::with_capacity(5 + msg.len());
    buf.push(status);
    drop(push_str(&mut buf, msg));
    drop(stream.write_all(&buf));
}

fn push_str(buf: &mut Vec<u8>, s: &str) -> Result<(), ExternalPluginError> {
    if s.len() > MAX_IPC_STRING_BYTES {
        return Err(ExternalPluginError::InvalidId(
            "IPC string exceeds maximum length".to_owned(),
        ));
    }
    let len = u32::try_from(s.len()).unwrap_or(0);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    Ok(())
}

fn read_u8(r: &mut impl io::Read) -> io::Result<u8> {
    let mut b = [0_u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u32(r: &mut impl io::Read) -> io::Result<u32> {
    let mut b = [0_u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_f32(r: &mut impl io::Read) -> io::Result<f32> {
    let mut b = [0_u8; 4];
    r.read_exact(&mut b)?;
    Ok(f32::from_le_bytes(b))
}

fn read_string(r: &mut impl io::Read) -> io::Result<String> {
    let len = usize::try_from(read_u32(r)?).unwrap_or(0);
    if len > MAX_IPC_STRING_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC string too large",
        ));
    }
    let mut bytes = vec![0_u8; len];
    r.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(test)]
mod tests {
    use klang_dsp::{AudioBuffer, AudioEffect as _, ExternalPluginBridge};

    use super::*;

    const WORKER_ENV_MODE: &str = "KLANG_TEST_DSP_WORKER_MODE";

    #[derive(Debug)]
    struct TestWorkerHost {
        mode: String,
    }

    #[derive(Debug)]
    struct TestWorkerProc {
        mode: String,
        gain: f32,
        blocks: usize,
    }

    impl ExternalAudioProcessor for TestWorkerProc {
        fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {}

        fn reset(&mut self) {
            self.blocks = 0;
        }

        fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
            self.blocks += 1;
            match self.mode.as_str() {
                "crash_second" if self.blocks >= 2 => {
                    std::process::abort();
                }
                "hang" => {
                    std::thread::sleep(Duration::from_secs(5));
                    true
                }
                _ => {
                    for s in &mut *left {
                        *s *= self.gain;
                    }
                    for s in &mut *right {
                        *s *= self.gain;
                    }
                    true
                }
            }
        }

        fn set_parameter(&mut self, id: &str, value: f32) -> bool {
            if id == "gain" {
                self.gain = value;
                return true;
            }
            false
        }

        fn latency_samples(&self) -> usize {
            64
        }
    }

    impl ExternalPluginHost for TestWorkerHost {
        fn discover(&self) -> Vec<ExternalPluginDescriptor> {
            Vec::new()
        }

        fn inspect_params(
            &self,
            _format: ExternalPluginFormat,
            _plugin_id: &str,
        ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
            if self.mode == "crash_inspect" {
                std::process::abort();
            }
            Ok(vec![ExternalParamDescriptor {
                id: "gain".to_owned(),
                name: "Gain".to_owned(),
                min: 0.0,
                max: 2.0,
                default: 0.5,
                current: 0.5,
                is_toggle: false,
                is_stepped: false,
                unit: Some("x".to_owned()),
            }])
        }

        fn instantiate(
            &self,
            state: &ExternalPluginState,
            _sample_rate_hz: f32,
            _max_block_size: usize,
        ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError> {
            let gain = state.parameters.get("gain").copied().unwrap_or(0.5);
            Ok(Box::new(TestWorkerProc {
                mode: self.mode.clone(),
                gain,
                blocks: 0,
            }))
        }
    }

    /// Helper test entry point invoked by the parent tests as a child worker process.
    #[test]
    fn isolated_worker_test_helper() {
        let Ok(mode) = std::env::var(WORKER_ENV_MODE) else {
            return;
        };
        let Some(sock_arg) = std::env::args().next_back() else {
            return;
        };
        let host = TestWorkerHost { mode };
        drop(run_dsp_worker_with_host(Path::new(&sock_arg), &host));
    }

    fn make_test_host(mode: &str) -> IsolatedPluginHost {
        let exe = std::env::current_exe().unwrap();
        IsolatedPluginHost::new(
            exe,
            vec![
                "--exact".to_owned(),
                "isolated::tests::isolated_worker_test_helper".to_owned(),
                "--".to_owned(),
            ],
        )
        .with_env(WORKER_ENV_MODE, mode)
        // Generous: a loaded CI machine can stall a cross-process round trip well past 100 ms.
        // The hang test overrides this with a short timeout (its worker sleeps for 5 s).
        .with_process_timeout(Duration::from_secs(2))
        .with_control_timeout(Duration::from_secs(5))
    }

    #[test]
    fn isolated_host_processes_audio_params_and_inspect_across_processes() {
        let host = make_test_host("gain");
        let params = host
            .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/gain")
            .unwrap();
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].id, "gain");
        assert_eq!(params[0].unit.as_deref(), Some("x"));

        let state = ExternalPluginState {
            plugin_id: "http://test.example/gain".to_owned(),
            format: ExternalPluginFormat::Lv2,
            parameters: BTreeMap::from([("gain".to_owned(), 0.5_f32)]),
            state_blob_b64: None,
        };
        let mut proc = host.instantiate(&state, 48_000.0, 256).unwrap();
        assert_eq!(proc.latency_samples(), 64);

        let mut left = [1.0_f32; 16];
        let mut right = [-0.5_f32; 16];
        assert!(proc.process_stereo(&mut left, &mut right));
        assert!((left[0] - 0.5).abs() < 1e-6);
        assert!((right[0] + 0.25).abs() < 1e-6);

        assert!(proc.set_parameter("gain", 0.25));
        left.fill(1.0);
        right.fill(1.0);
        assert!(proc.process_stereo(&mut left, &mut right));
        assert!((left[0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn isolated_host_survives_worker_abort_and_bypasses_cleanly() {
        let host = make_test_host("crash_second");
        let state = ExternalPluginState {
            plugin_id: "http://test.example/crashy".to_owned(),
            format: ExternalPluginFormat::Clap,
            parameters: BTreeMap::from([("gain".to_owned(), 0.5_f32)]),
            state_blob_b64: None,
        };
        let proc = host.instantiate(&state, 48_000.0, 128).unwrap();
        let mut bridge = ExternalPluginBridge::new(state, proc);

        // First block succeeds with 0.5x gain.
        let mut left = [0.8_f32; 32];
        let mut right = [0.8_f32; 32];
        let mut buf = AudioBuffer::new(&mut left, &mut right);
        bridge.process(&mut buf);
        assert!(!bridge.is_faulted());
        assert!((left[0] - 0.4).abs() < 1e-6);

        // Second block aborts the worker; parent survives and dry audio passes through.
        left.fill(0.75);
        right.fill(-0.25);
        let mut buf2 = AudioBuffer::new(&mut left, &mut right);
        bridge.process(&mut buf2);
        assert!(bridge.is_faulted());
        assert!((left[0] - 0.75).abs() < 1e-6);
        assert!((right[0] + 0.25).abs() < 1e-6);

        // Third block stays bypassed cleanly.
        left.fill(0.6);
        right.fill(0.6);
        let mut buf3 = AudioBuffer::new(&mut left, &mut right);
        bridge.process(&mut buf3);
        assert!((left[0] - 0.6).abs() < 1e-6);
    }

    #[test]
    fn worker_socket_dir_must_be_private_and_ours() {
        let tmp = tempfile::tempdir().unwrap();
        let uid = fs::metadata("/proc/self").unwrap().uid();

        let fresh = tmp.path().join("fresh");
        ensure_private_dir(&fresh, uid).unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);
        // An existing private dir of ours is reused.
        ensure_private_dir(&fresh, uid).unwrap();

        let shared = tmp.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        let err = ensure_private_dir(&shared, uid).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("mode 755"), "{err}");

        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&fresh, &link).unwrap();
        assert!(
            ensure_private_dir(&link, uid)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );

        // Someone else's directory (simulated by expecting a different uid) is refused.
        let foreign = ensure_private_dir(&fresh, uid.wrapping_add(1)).unwrap_err();
        assert!(foreign.to_string().contains("owned by uid"), "{foreign}");
    }

    #[test]
    fn isolated_host_survives_inspect_crash_and_process_hang() {
        let crash_host = make_test_host("crash_inspect");
        let err = crash_host
            .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/crash")
            .unwrap_err();
        assert!(matches!(err, ExternalPluginError::LoadFailed(_)));

        let hang_host = make_test_host("hang").with_process_timeout(Duration::from_millis(60));
        let state = ExternalPluginState {
            plugin_id: "http://test.example/hang".to_owned(),
            format: ExternalPluginFormat::Lv2,
            parameters: BTreeMap::new(),
            state_blob_b64: None,
        };
        let proc = hang_host.instantiate(&state, 48_000.0, 64).unwrap();
        let mut bridge = ExternalPluginBridge::new(state, proc);
        let mut left = [0.5_f32; 16];
        let mut right = [0.5_f32; 16];
        let mut buf = AudioBuffer::new(&mut left, &mut right);
        bridge.process(&mut buf);
        assert!(bridge.is_faulted());
        assert!((left[0] - 0.5).abs() < 1e-6);
    }
}
