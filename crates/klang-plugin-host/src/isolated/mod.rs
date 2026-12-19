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
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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
const MAX_INSPECT_PARAMS: usize = 2048;
const MAX_INSPECT_PARAM_ID_BYTES: usize = 512;
const MAX_INSPECT_PARAM_NAME_BYTES: usize = 1024;
const MAX_INSPECT_PARAM_UNIT_BYTES: usize = 128;
const MAX_INSPECT_TOTAL_STRING_BYTES: usize = 512 * 1024;
const MAX_ERROR_STRING_BYTES: usize = 4096;
const MAX_RT_PARAM_ID_BYTES: usize = MAX_INSPECT_PARAM_ID_BYTES;
const COMMAND_RING_CAPACITY: usize = 256;
const PIPELINE_QUEUED_BLOCKS: usize = 2;
const PIPELINE_MIN_QUEUE_FRAMES: usize = 8192;
const DROP_JOIN_TIMEOUT: Duration = Duration::from_millis(300);
const DROP_KILL_WAIT: Duration = Duration::from_millis(100);
const REAP_GRACE: Duration = Duration::from_millis(100);
const REAP_TIMEOUT: Duration = Duration::from_millis(500);
const REAP_POLL: Duration = Duration::from_millis(2);
const IDLE_POLL_INTERVAL: Duration = Duration::from_micros(100);
const KILL_COMMAND_PATH: &str = "/usr/bin:/bin";
const WORKER_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "CLAP_PATH",
    "LV2_PATH",
    "LANG",
    "LC_ALL",
];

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
            .stderr(Stdio::null())
            .env_clear()
            .process_group(0);
        for key in WORKER_ENV_ALLOWLIST {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        // Test-only overrides are applied last so the allowlist above still holds for production.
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
        let pgid = child.id();

        let deadline = Instant::now() + self.control_timeout;
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if let Ok(Some(status)) = child.try_wait() {
                        let _ = signal_process_group(pgid, "-KILL");
                        drop(fs::remove_file(&sock_path));
                        return Err(ExternalPluginError::LoadFailed(format!(
                            "dsp worker exited before connecting ({status})"
                        )));
                    }
                    if Instant::now() >= deadline {
                        reap_worker(&mut child, pgid, ReapMode::Immediate);
                        drop(fs::remove_file(&sock_path));
                        return Err(ExternalPluginError::HostUnavailable(
                            "timed out waiting for dsp worker to connect".to_owned(),
                        ));
                    }
                    std::thread::sleep(REAP_POLL);
                }
                Err(err) => {
                    reap_worker(&mut child, pgid, ReapMode::Immediate);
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
            reap_worker(&mut child, pgid, ReapMode::Immediate);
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
        let pgid = child.id();
        let res = (|| -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
            let mut req = Vec::with_capacity(6 + plugin_id.len());
            req.push(OP_INSPECT);
            req.push(encode_format(format));
            push_str(&mut req, plugin_id)?;
            stream
                .write_all(&req)
                .map_err(|err| ExternalPluginError::LoadFailed(format!("worker write: {err}")))?;

            let status =
                read_u8(&mut stream).map_err(|err| worker_crashed_err("inspect_params", &err))?;
            if status != STATUS_OK {
                let msg = read_string_bounded(&mut stream, MAX_ERROR_STRING_BYTES)
                    .unwrap_or_else(|_| "worker error".to_owned());
                return Err(decode_status_err(status, msg));
            }
            let raw_count =
                read_u32(&mut stream).map_err(|err| worker_crashed_err("inspect_params", &err))?;
            let count = usize::try_from(raw_count).unwrap_or(usize::MAX);
            if count > MAX_INSPECT_PARAMS {
                return Err(ExternalPluginError::LoadFailed(format!(
                    "dsp worker returned too many parameters ({count} > {MAX_INSPECT_PARAMS})"
                )));
            }
            let mut params = Vec::with_capacity(count);
            let mut string_budget = MAX_INSPECT_TOTAL_STRING_BYTES;
            for _ in 0..count {
                let id = read_budgeted_string(
                    &mut stream,
                    MAX_INSPECT_PARAM_ID_BYTES,
                    &mut string_budget,
                )
                .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let name = read_budgeted_string(
                    &mut stream,
                    MAX_INSPECT_PARAM_NAME_BYTES,
                    &mut string_budget,
                )
                .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let min = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let max = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let default = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let current = read_f32(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let flags = read_u8(&mut stream)
                    .map_err(|err| worker_crashed_err("inspect_params", &err))?;
                let unit_raw = read_budgeted_string(
                    &mut stream,
                    MAX_INSPECT_PARAM_UNIT_BYTES,
                    &mut string_budget,
                )
                .map_err(|err| worker_crashed_err("inspect_params", &err))?;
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

        let mode = if res.is_ok() {
            ReapMode::Graceful
        } else {
            ReapMode::Immediate
        };
        drop(stream);
        reap_worker(&mut child, pgid, mode);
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
        if state.parameters.len() > MAX_IPC_PARAMS {
            return Err(ExternalPluginError::LoadFailed(format!(
                "plugin state has too many parameters ({} > {MAX_IPC_PARAMS})",
                state.parameters.len()
            )));
        }
        let max_block = max_block_size.clamp(1, MAX_IPC_FRAMES);
        let (mut child, mut stream) = self.spawn_worker()?;
        let pgid = child.id();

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

            let status =
                read_u8(&mut stream).map_err(|err| worker_crashed_err("instantiate", &err))?;
            if status != STATUS_OK {
                let msg = read_string_bounded(&mut stream, MAX_ERROR_STRING_BYTES)
                    .unwrap_or_else(|_| "worker init failed".to_owned());
                return Err(decode_status_err(status, msg));
            }
            let latency =
                read_u32(&mut stream).map_err(|err| worker_crashed_err("instantiate", &err))?;
            Ok(usize::try_from(latency).unwrap_or(0))
        })();

        let latency_samples = match init_res {
            Ok(lat) => lat,
            Err(err) => {
                drop(stream);
                reap_worker(&mut child, pgid, ReapMode::Immediate);
                return Err(err);
            }
        };

        let processor = start_audio_pipeline(
            state,
            child,
            pgid,
            stream,
            max_block,
            latency_samples,
            self.process_timeout,
        )?;
        Ok(Box::new(processor))
    }
}

fn start_audio_pipeline(
    state: &ExternalPluginState,
    mut child: Child,
    pgid: u32,
    stream: UnixStream,
    max_block: usize,
    latency_samples: usize,
    process_timeout: Duration,
) -> Result<IsolatedAudioProcessor, ExternalPluginError> {
    drop(stream.set_read_timeout(Some(process_timeout)));
    drop(stream.set_write_timeout(Some(process_timeout)));
    let queue_frames = max_block
        .saturating_mul(PIPELINE_QUEUED_BLOCKS + 1)
        .max(PIPELINE_MIN_QUEUE_FRAMES);
    let max_supported_block = (queue_frames / (PIPELINE_QUEUED_BLOCKS + 1))
        .min(MAX_IPC_FRAMES)
        .max(max_block);
    let input_capacity = queue_frames.saturating_mul(2);
    let output_capacity = queue_frames
        .saturating_add(max_supported_block)
        .saturating_mul(2);
    let cmd_capacity = COMMAND_RING_CAPACITY.max(state.parameters.len().saturating_add(64));
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(cmd_capacity);
    let (input_tx, input_rx) = rtrb::RingBuffer::new(input_capacity);
    let (mut output_tx, output_rx) = rtrb::RingBuffer::new(output_capacity);
    // Prime the output stream with one max_block of silence so the worker processes
    // asynchronously with a fixed one-block pipeline delay.
    let prime_samples = max_block.saturating_mul(2);
    if !(0..prime_samples).all(|_| output_tx.push(0.0).is_ok()) {
        drop(stream);
        reap_worker(&mut child, pgid, ReapMode::Immediate);
        return Err(ExternalPluginError::HostUnavailable(
            "failed to prime isolated DSP audio pipeline".to_owned(),
        ));
    }

    let scratch = IpcScratch {
        left: vec![0.0_f32; max_block],
        right: vec![0.0_f32; max_block],
        wire_in: Vec::with_capacity(5 + max_block * 8),
        wire_out: vec![0_u8; 1 + max_block * 8],
        ctrl_wire: Vec::with_capacity(1 + 4 + MAX_RT_PARAM_ID_BYTES + 4),
    };
    let faulted = Arc::new(AtomicBool::new(false));
    let plugin_latency = Arc::new(AtomicUsize::new(latency_samples));
    let stop_ipc = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let (handoff_tx, handoff_rx) = std::sync::mpsc::channel::<IpcResources>();
    let thread_stop = Arc::clone(&stop_ipc);
    let thread_fault = Arc::clone(&faulted);
    let thread_latency = Arc::clone(&plugin_latency);
    let spawn_res = std::thread::Builder::new()
        .name(format!("klang-dsp-ipc-{}", state.plugin_id))
        .spawn(move || {
            run_ipc_thread(&handoff_rx, &thread_stop, &thread_fault, &thread_latency);
            let _send_result = done_tx.send(());
        });
    let ipc_thread = match spawn_res {
        Ok(handle) => handle,
        Err(err) => {
            drop(stream);
            reap_worker(&mut child, pgid, ReapMode::Immediate);
            return Err(ExternalPluginError::HostUnavailable(format!(
                "failed to spawn dsp IPC thread: {err}"
            )));
        }
    };
    let resources = IpcResources {
        child,
        pgid,
        stream,
        cmd_rx,
        input_rx,
        output_tx,
        scratch,
        max_block,
    };
    if let Err(handoff_err) = handoff_tx.send(resources) {
        drop(ipc_thread);
        let IpcResources {
            child: mut worker_child,
            pgid: worker_pgid,
            stream: worker_stream,
            ..
        } = handoff_err.0;
        drop(worker_stream);
        reap_worker(&mut worker_child, worker_pgid, ReapMode::Immediate);
        return Err(ExternalPluginError::HostUnavailable(
            "dsp IPC thread exited before start".to_owned(),
        ));
    }

    Ok(IsolatedAudioProcessor {
        plugin_id: state.plugin_id.clone(),
        pgid,
        max_block,
        max_supported_block,
        cmd_tx,
        input_tx,
        output_rx,
        output_skip_frames: 0,
        faulted,
        plugin_latency,
        stop_ipc,
        done_rx,
        ipc_thread: Some(ipc_thread),
    })
}

/// RT-safe proxy processor streaming audio blocks to/from an isolated worker over lock-free
/// `rtrb` rings serviced by a dedicated IPC thread.
///
/// `process_stereo` and `set_parameter` never touch the socket, wait on timeouts, or allocate:
/// they enqueue work on the request ring and drain completed output samples. The pipeline adds
/// one `max_block` of latency, reported by [`ExternalAudioProcessor::latency_samples`]. Worker
/// crashes, timeouts, and ring/protocol failures set a shared fault flag that is observed
/// without blocking on the next callback; `false` then bypasses the slot with dry audio.
struct IsolatedAudioProcessor {
    plugin_id: String,
    pgid: u32,
    max_block: usize,
    max_supported_block: usize,
    cmd_tx: rtrb::Producer<RtCommand>,
    input_tx: rtrb::Producer<f32>,
    output_rx: rtrb::Consumer<f32>,
    /// Frames previously underrun (passed dry) whose late worker output must be discarded so
    /// pipeline latency never drifts or overflows `output_rx`.
    output_skip_frames: usize,
    faulted: Arc<AtomicBool>,
    plugin_latency: Arc<AtomicUsize>,
    stop_ipc: Arc<AtomicBool>,
    done_rx: std::sync::mpsc::Receiver<()>,
    ipc_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for IsolatedAudioProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IsolatedAudioProcessor")
            .field("plugin_id", &self.plugin_id)
            .field(
                "latency_samples",
                &self
                    .plugin_latency
                    .load(Ordering::Relaxed)
                    .saturating_add(self.max_block),
            )
            .field("faulted", &self.faulted.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for IsolatedAudioProcessor {
    fn drop(&mut self) {
        self.stop_ipc.store(true, Ordering::Release);
        let mut finished = matches!(
            self.done_rx.recv_timeout(DROP_JOIN_TIMEOUT),
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        let mut thread_joined = false;
        if finished && let Some(handle) = self.ipc_thread.take() {
            thread_joined = handle.join().is_ok();
        }
        if !thread_joined {
            // The IPC thread is still blocked on worker I/O, stuck, or panicked: kill the whole
            // worker process group, then give cleanup a short bounded moment to reap it.
            let _ = signal_process_group(self.pgid, "-KILL");
            if !finished {
                finished = matches!(
                    self.done_rx.recv_timeout(DROP_KILL_WAIT),
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
                );
                if !finished {
                    // Detach: the thread owns the child and observed the group kill/EOF.
                    drop(self.ipc_thread.take());
                }
            }
        }
    }
}

impl ExternalAudioProcessor for IsolatedAudioProcessor {
    fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize) {
        if self.faulted.load(Ordering::Acquire) {
            return;
        }
        let target_max_block = max_block_size
            .max(self.max_block)
            .min(self.max_supported_block);
        let max_block = u32::try_from(target_max_block).unwrap_or(0);
        let cmd = RtCommand::Prepare {
            sample_rate_hz,
            max_block,
        };
        if self.cmd_tx.push(cmd).is_ok() {
            self.max_block = target_max_block;
            return;
        }
        // `prepare` is off-RT: retry briefly if the IPC command ring is temporarily full.
        let deadline = Instant::now() + REAP_GRACE;
        while Instant::now() < deadline {
            if self.faulted.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(REAP_POLL);
            if self.cmd_tx.push(cmd).is_ok() {
                self.max_block = target_max_block;
                return;
            }
        }
        self.faulted.store(true, Ordering::Release);
    }

    fn reset(&mut self) {
        if self.faulted.load(Ordering::Acquire) {
            return;
        }
        if self.cmd_tx.push(RtCommand::Reset).is_err() {
            self.faulted.store(true, Ordering::Release);
        }
    }

    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        if self.faulted.load(Ordering::Acquire) {
            return false;
        }
        let total_frames = left.len().min(right.len());
        if total_frames == 0 {
            return true;
        }
        // The async pipeline is primed with `self.max_block` frames of latency, so a single RT
        // callback cannot drain more than `self.max_block` frames without perpetually underrunning
        // the tail and alternating wet/dry output. Fault cleanly to bypass dry instead.
        if total_frames > self.max_block {
            self.faulted.store(true, Ordering::Release);
            return false;
        }
        let Some(l_slice) = left.get_mut(..total_frames) else {
            self.faulted.store(true, Ordering::Release);
            return false;
        };
        let Some(r_slice) = right.get_mut(..total_frames) else {
            self.faulted.store(true, Ordering::Release);
            return false;
        };
        let sample_count = total_frames.saturating_mul(2);
        if self.cmd_tx.is_full() || self.input_tx.slots() < sample_count {
            self.faulted.store(true, Ordering::Release);
            return false;
        }
        let frames_u32 = u32::try_from(total_frames).unwrap_or(0);
        for (&l, &r) in l_slice.iter().zip(r_slice.iter()) {
            if self.input_tx.push(l).is_err() || self.input_tx.push(r).is_err() {
                self.faulted.store(true, Ordering::Release);
                return false;
            }
        }
        if self
            .cmd_tx
            .push(RtCommand::Audio { frames: frames_u32 })
            .is_err()
        {
            self.faulted.store(true, Ordering::Release);
            return false;
        }
        // Discard late worker frames from earlier underruns so ring backlog stays bounded.
        while self.output_skip_frames > 0 && self.output_rx.slots() >= 2 {
            if self.output_rx.pop().is_err() || self.output_rx.pop().is_err() {
                self.faulted.store(true, Ordering::Release);
                return false;
            }
            self.output_skip_frames -= 1;
        }
        // Drain any completed output frames; not-yet-available frames stay dry while the
        // worker catches up rather than blocking the audio thread.
        let mut drained = 0;
        for (l_dst, r_dst) in l_slice.iter_mut().zip(r_slice.iter_mut()) {
            if self.output_rx.slots() < 2 {
                break;
            }
            let Ok(out_l) = self.output_rx.pop() else {
                break;
            };
            let Ok(out_r) = self.output_rx.pop() else {
                self.faulted.store(true, Ordering::Release);
                return false;
            };
            *l_dst = out_l;
            *r_dst = out_r;
            drained += 1;
        }
        self.output_skip_frames = self
            .output_skip_frames
            .saturating_add(total_frames - drained);
        true
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if self.faulted.load(Ordering::Acquire) || !value.is_finite() {
            return false;
        }
        let id_bytes = id.as_bytes();
        if id_bytes.len() > MAX_RT_PARAM_ID_BYTES {
            return false;
        }
        let mut bytes = [0_u8; MAX_RT_PARAM_ID_BYTES];
        let Some(dst) = bytes.get_mut(..id_bytes.len()) else {
            return false;
        };
        dst.copy_from_slice(id_bytes);
        let Ok(len) = u16::try_from(id_bytes.len()) else {
            return false;
        };
        self.cmd_tx
            .push(RtCommand::SetParam {
                id: ParamId { len, bytes },
                value,
            })
            .is_ok()
    }

    fn latency_samples(&self) -> usize {
        self.plugin_latency
            .load(Ordering::Relaxed)
            .saturating_add(self.max_block)
    }
}

#[derive(Clone, Copy)]
struct ParamId {
    len: u16,
    bytes: [u8; MAX_RT_PARAM_ID_BYTES],
}

#[expect(
    clippy::large_enum_variant,
    reason = "RT-safe ring buffer command cannot heap-allocate ParamId"
)]
#[derive(Clone, Copy)]
enum RtCommand {
    Audio { frames: u32 },
    SetParam { id: ParamId, value: f32 },
    Reset,
    Prepare { sample_rate_hz: f32, max_block: u32 },
}

struct IpcScratch {
    left: Vec<f32>,
    right: Vec<f32>,
    wire_in: Vec<u8>,
    wire_out: Vec<u8>,
    ctrl_wire: Vec<u8>,
}

struct IpcResources {
    child: Child,
    pgid: u32,
    stream: UnixStream,
    cmd_rx: rtrb::Consumer<RtCommand>,
    input_rx: rtrb::Consumer<f32>,
    output_tx: rtrb::Producer<f32>,
    scratch: IpcScratch,
    max_block: usize,
}

enum IpcOutcome {
    Graceful,
    Faulted,
}

#[derive(Clone, Copy)]
enum ReapMode {
    Graceful,
    Immediate,
}

fn run_ipc_thread(
    handoff_rx: &std::sync::mpsc::Receiver<IpcResources>,
    stop: &AtomicBool,
    faulted: &AtomicBool,
    plugin_latency: &AtomicUsize,
) {
    let Ok(mut resources) = handoff_rx.recv() else {
        return;
    };
    let outcome = loop {
        if stop.load(Ordering::Acquire) {
            break IpcOutcome::Graceful;
        }
        if let Ok(cmd) = resources.cmd_rx.pop() {
            let result = match cmd {
                RtCommand::Audio { frames } => handle_audio_command(
                    &mut resources.stream,
                    &mut resources.input_rx,
                    &mut resources.output_tx,
                    &mut resources.scratch,
                    resources.max_block,
                    frames,
                ),
                RtCommand::SetParam { id, value } => handle_set_param_command(
                    &mut resources.stream,
                    &mut resources.scratch,
                    &id,
                    value,
                ),
                RtCommand::Reset => handle_reset_command(&mut resources.stream),
                RtCommand::Prepare {
                    sample_rate_hz,
                    max_block,
                } => handle_prepare_command(
                    &mut resources,
                    plugin_latency,
                    sample_rate_hz,
                    max_block,
                ),
            };
            if result.is_err() {
                break IpcOutcome::Faulted;
            }
        } else {
            if resources.cmd_rx.is_abandoned() {
                break IpcOutcome::Graceful;
            }
            std::thread::sleep(IDLE_POLL_INTERVAL);
        }
    };
    let graceful = matches!(outcome, IpcOutcome::Graceful);
    if !graceful {
        faulted.store(true, Ordering::Release);
    }
    let mode = if graceful {
        ReapMode::Graceful
    } else {
        ReapMode::Immediate
    };
    let IpcResources {
        mut child,
        pgid,
        stream,
        ..
    } = resources;
    drop(stream);
    reap_worker(&mut child, pgid, mode);
}

fn handle_audio_command(
    stream: &mut UnixStream,
    input_rx: &mut rtrb::Consumer<f32>,
    output_tx: &mut rtrb::Producer<f32>,
    scratch: &mut IpcScratch,
    max_block: usize,
    frames_u32: u32,
) -> io::Result<()> {
    let frames = usize::try_from(frames_u32)
        .map_err(|_err| io::Error::other("invalid isolated audio frame count"))?;
    if frames == 0 || frames > max_block {
        return Err(io::Error::other("invalid isolated audio frame count"));
    }
    let byte_count = frames
        .checked_mul(8)
        .ok_or_else(|| io::Error::other("isolated audio frame count overflow"))?;
    let IpcScratch {
        left: left_buf,
        right: right_buf,
        wire_in,
        wire_out,
        ..
    } = scratch;
    let Some(left) = left_buf.get_mut(..frames) else {
        return Err(io::Error::other("isolated audio scratch too small"));
    };
    let Some(right) = right_buf.get_mut(..frames) else {
        return Err(io::Error::other("isolated audio scratch too small"));
    };
    for (dst_l, dst_r) in left.iter_mut().zip(right.iter_mut()) {
        *dst_l = input_rx
            .pop()
            .map_err(|_err| io::Error::other("isolated audio input ring underrun"))?;
        *dst_r = input_rx
            .pop()
            .map_err(|_err| io::Error::other("isolated audio input ring underrun"))?;
    }
    wire_in.clear();
    wire_in.push(OP_PROCESS);
    wire_in.extend_from_slice(&frames_u32.to_le_bytes());
    for &sample in &*left {
        wire_in.extend_from_slice(&sample.to_le_bytes());
    }
    for &sample in &*right {
        wire_in.extend_from_slice(&sample.to_le_bytes());
    }
    stream.write_all(wire_in)?;
    let response_len = 1 + byte_count;
    let Some(wire_out_slice) = wire_out.get_mut(..response_len) else {
        return Err(io::Error::other("isolated audio response buffer too small"));
    };
    stream.read_exact(wire_out_slice)?;
    if wire_out_slice.first().copied() != Some(1) {
        return Err(io::Error::other(
            "isolated DSP worker reported processing failure",
        ));
    }
    let Some(body) = wire_out_slice.get(1..response_len) else {
        return Err(io::Error::other("invalid isolated audio response"));
    };
    let left_byte_len = frames
        .checked_mul(4)
        .ok_or_else(|| io::Error::other("isolated audio frame count overflow"))?;
    let Some(left_bytes) = body.get(..left_byte_len) else {
        return Err(io::Error::other("truncated isolated audio response"));
    };
    let Some(right_bytes) = body.get(left_byte_len..byte_count) else {
        return Err(io::Error::other("truncated isolated audio response"));
    };
    decode_f32_samples(left_bytes, left)?;
    decode_f32_samples(right_bytes, right)?;
    for (&l, &r) in left.iter().zip(right.iter()) {
        if output_tx.push(l).is_err() || output_tx.push(r).is_err() {
            return Err(io::Error::other("isolated audio output ring overflow"));
        }
    }
    Ok(())
}

fn decode_f32_samples(bytes: &[u8], out: &mut [f32]) -> io::Result<()> {
    if bytes.len() != out.len().saturating_mul(4) {
        return Err(io::Error::other("decoded isolated audio sample mismatch"));
    }
    let (chunks, rest) = bytes.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(io::Error::other("truncated isolated audio sample"));
    }
    for (dst, chunk) in out.iter_mut().zip(chunks.iter()) {
        *dst = f32::from_le_bytes(*chunk);
    }
    Ok(())
}

fn handle_set_param_command(
    stream: &mut UnixStream,
    scratch: &mut IpcScratch,
    id: &ParamId,
    value: f32,
) -> io::Result<()> {
    let len = usize::from(id.len);
    let Some(id_bytes) = id.bytes.get(..len) else {
        return Err(io::Error::other("invalid isolated parameter id length"));
    };
    let len_u32 =
        u32::try_from(len).map_err(|_err| io::Error::other("isolated parameter id too long"))?;
    scratch.ctrl_wire.clear();
    scratch.ctrl_wire.push(OP_SET_PARAM);
    scratch.ctrl_wire.extend_from_slice(&len_u32.to_le_bytes());
    scratch.ctrl_wire.extend_from_slice(id_bytes);
    scratch.ctrl_wire.extend_from_slice(&value.to_le_bytes());
    stream.write_all(&scratch.ctrl_wire)?;
    let mut ack = [0_u8; 1];
    stream.read_exact(&mut ack)?;
    Ok(())
}

fn handle_reset_command(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(&[OP_RESET])?;
    let mut ack = [0_u8; 1];
    stream.read_exact(&mut ack)?;
    if ack.first().copied() != Some(1) {
        return Err(io::Error::other("isolated DSP worker reset failed"));
    }
    Ok(())
}

fn handle_prepare_command(
    resources: &mut IpcResources,
    plugin_latency: &AtomicUsize,
    sample_rate_hz: f32,
    max_block: u32,
) -> io::Result<()> {
    let mut req = [0_u8; 9];
    if let Some(op_slot) = req.first_mut() {
        *op_slot = OP_PREPARE;
    }
    if let Some(sr_slot) = req.get_mut(1..5) {
        sr_slot.copy_from_slice(&sample_rate_hz.to_le_bytes());
    }
    if let Some(mb_slot) = req.get_mut(5..9) {
        mb_slot.copy_from_slice(&max_block.to_le_bytes());
    }
    resources.stream.write_all(&req)?;
    let mut resp = [0_u8; 5];
    resources.stream.read_exact(&mut resp)?;
    if resp.first().copied() != Some(1) {
        return Err(io::Error::other("isolated DSP worker prepare failed"));
    }
    let Some(latency_bytes) = resp.get(1..5) else {
        return Err(io::Error::other("invalid isolated prepare response"));
    };
    let Ok(raw) = <[u8; 4]>::try_from(latency_bytes) else {
        return Err(io::Error::other("invalid isolated prepare latency"));
    };
    let latency = u32::from_le_bytes(raw);
    plugin_latency.store(usize::try_from(latency).unwrap_or(0), Ordering::Relaxed);

    let new_max_block = usize::try_from(max_block)
        .map_err(|_err| io::Error::other("invalid isolated prepare max_block"))?;
    if new_max_block > resources.max_block {
        let extra_frames = new_max_block - resources.max_block;
        let byte_count = new_max_block
            .checked_mul(8)
            .ok_or_else(|| io::Error::other("isolated prepare max_block overflow"))?;
        let wire_in_needed = 5_usize
            .checked_add(byte_count)
            .ok_or_else(|| io::Error::other("isolated prepare max_block overflow"))?;
        let wire_out_needed = 1_usize
            .checked_add(byte_count)
            .ok_or_else(|| io::Error::other("isolated prepare max_block overflow"))?;
        resources.scratch.left.resize(new_max_block, 0.0);
        resources.scratch.right.resize(new_max_block, 0.0);
        if resources.scratch.wire_in.capacity() < wire_in_needed {
            resources
                .scratch
                .wire_in
                .reserve(wire_in_needed.saturating_sub(resources.scratch.wire_in.len()));
        }
        resources.scratch.wire_out.resize(wire_out_needed, 0);
        let extra_samples = extra_frames.saturating_mul(2);
        for _ in 0..extra_samples {
            if resources.output_tx.push(0.0).is_err() {
                return Err(io::Error::other(
                    "isolated audio output ring overflow while resizing pipeline",
                ));
            }
        }
        resources.max_block = new_max_block;
    }
    Ok(())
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
    let Ok(raw_param_count) = read_u32(stream) else {
        return;
    };
    let param_count = usize::try_from(raw_param_count).unwrap_or(usize::MAX);
    if param_count > MAX_IPC_PARAMS {
        write_error_response(
            stream,
            STATUS_LOAD_FAILED,
            &format!("too many plugin parameters ({param_count} > {MAX_IPC_PARAMS})"),
        );
        return;
    }
    let mut parameters = BTreeMap::new();
    for _ in 0..param_count {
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

fn signal_process_group(pgid: u32, sig: &str) -> bool {
    let target = format!("-{pgid}");
    let mut cmd = Command::new("kill");
    cmd.args([sig, "--", &target])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(path) = std::env::var_os("PATH").filter(|v| !v.is_empty()) {
        cmd.env("PATH", path);
    } else {
        cmd.env("PATH", KILL_COMMAND_PATH);
    }
    match cmd.status() {
        Ok(status) => status.success(),
        Err(err) => {
            warn!(
                pgid,
                signal = sig,
                error = %err,
                "failed to invoke kill for dsp worker process group"
            );
            false
        }
    }
}

fn wait_bounded(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(REAP_POLL);
    }
}

fn reap_worker(child: &mut Child, pgid: u32, mode: ReapMode) {
    if matches!(mode, ReapMode::Graceful) && wait_bounded(child, REAP_GRACE) {
        let _ = signal_process_group(pgid, "-KILL");
        return;
    }
    let _ = signal_process_group(pgid, "-KILL");
    if !wait_bounded(child, REAP_TIMEOUT) {
        drop(child.kill());
        let _ = wait_bounded(child, REAP_TIMEOUT);
    }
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

fn worker_crashed_err(op: &str, err: &io::Error) -> ExternalPluginError {
    ExternalPluginError::LoadFailed(format!("dsp worker failed during {op}: {err}"))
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

fn read_string_bounded(r: &mut impl io::Read, max_bytes: usize) -> io::Result<String> {
    let len = usize::try_from(read_u32(r)?).unwrap_or(usize::MAX);
    if len > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC string too large",
        ));
    }
    let mut bytes = vec![0_u8; len];
    r.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn read_string(r: &mut impl io::Read) -> io::Result<String> {
    read_string_bounded(r, MAX_IPC_STRING_BYTES)
}

fn read_budgeted_string(
    r: &mut impl io::Read,
    max_bytes: usize,
    budget: &mut usize,
) -> io::Result<String> {
    let value = read_string_bounded(r, max_bytes)?;
    if value.len() > *budget {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC inspect descriptor budget exceeded",
        ));
    }
    *budget -= value.len();
    Ok(value)
}

#[cfg(test)]
mod tests;
