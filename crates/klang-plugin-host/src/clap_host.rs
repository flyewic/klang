//! Native CLAP audio plugin host built on `clack-host` and `clack-extensions`.
//!
//! CLAP requires plugin creation, activation, state I/O, deactivation, and destruction to run
//! on a designated main thread while audio processing runs on the real-time thread. To satisfy
//! that contract cleanly, [`ClapHost`] owns a dedicated background main-thread actor that
//! holds all [`PluginInstance`] handles and sends [`PluginAudioProcessor`] handles (which are
//! `Send`) to [`ClapAudioProcessor`] for real-time execution. Dropping [`ClapAudioProcessor`]
//! (always off-RT via `DspNodeController::drain_trash`) returns the processor to the CLAP main
//! thread for clean deactivation.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fmt;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use clack_extensions::audio_ports::{
    AudioPortInfoBuffer, AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl, PluginAudioPorts,
};
use clack_extensions::latency::{HostLatency, HostLatencyImpl, PluginLatency};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamInfoBuffer,
    ParamInfoFlags, ParamRescanFlags, PluginParams,
};
use clack_extensions::state::{HostState, HostStateImpl, PluginState};
use clack_host::events::event_types::ParamValueEvent;
use clack_host::events::io::{EventBuffer, InputEvents, OutputEvents};
use clack_host::prelude::*;
use klang_dsp::{
    ExternalAudioProcessor, ExternalParamDescriptor, ExternalPluginDescriptor, ExternalPluginError,
    ExternalPluginFormat, ExternalPluginState, default_clap_paths,
};
use tracing::warn;

const MAX_SCAN_DEPTH: usize = 6;
const MAX_PENDING_PARAM_EVENTS: usize = 32;
const MAX_AUDIO_PORTS: usize = 8;

struct KlangHostShared;

impl SharedHandler<'_> for KlangHostShared {
    fn initializing(&self, _instance: InitializingPluginHandle<'_>) {}
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

impl HostParamsImplShared for KlangHostShared {
    fn request_flush(&self) {}
}

struct KlangHostMainThread;

impl MainThreadHandler<'_> for KlangHostMainThread {}

impl HostParamsImplMainThread for KlangHostMainThread {
    fn rescan(&self, _flags: ParamRescanFlags) {}
    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

impl HostStateImpl for KlangHostMainThread {
    fn mark_dirty(&self) {}
}

impl HostLatencyImpl for KlangHostMainThread {
    fn changed(&self) {}
}

impl HostAudioPortsImpl for KlangHostMainThread {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        false
    }

    fn rescan(&self, _flags: AudioPortRescanFlags) {}
}

struct KlangClapHost;

impl HostHandlers for KlangClapHost {
    type Shared<'a> = KlangHostShared;
    type MainThread<'a> = KlangHostMainThread;
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<'_, Self>, _shared: &Self::Shared<'_>) {
        builder
            .register::<HostAudioPorts>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>();
    }
}

enum MainThreadCmd {
    Discover {
        reply: mpsc::Sender<Vec<ExternalPluginDescriptor>>,
    },
    InspectParams {
        plugin_id: String,
        reply: mpsc::Sender<Result<Vec<ExternalParamDescriptor>, ExternalPluginError>>,
    },
    Instantiate {
        state: ExternalPluginState,
        sample_rate_hz: f32,
        max_block_size: usize,
        reply: mpsc::Sender<Result<ActivatedClap, ExternalPluginError>>,
    },
    Deactivate {
        instance_id: u64,
        processor: PluginAudioProcessor<KlangClapHost>,
    },
}

struct ActivatedClap {
    instance_id: u64,
    processor: PluginAudioProcessor<KlangClapHost>,
    param_map: HashMap<String, ClapId>,
    latency_samples: usize,
    max_frames: usize,
    in_port_channels: Vec<usize>,
    out_port_channels: Vec<usize>,
    initial_params: Vec<(ClapId, f64)>,
}

struct LiveClapInstance {
    instance: PluginInstance<KlangClapHost>,
    _entry: PluginEntry,
}

/// Thread-safe handle to the CLAP main-thread actor.
pub(crate) struct ClapHost {
    tx: Mutex<mpsc::Sender<MainThreadCmd>>,
}

impl fmt::Debug for ClapHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClapHost").finish_non_exhaustive()
    }
}

impl ClapHost {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::channel::<MainThreadCmd>();
        let spawn_res = thread::Builder::new()
            .name("klang-clap-main".to_owned())
            .spawn(move || run_clap_main_thread(&rx));
        if let Err(err) = spawn_res {
            warn!(error = %err, "failed to spawn CLAP main thread");
        }
        Self { tx: Mutex::new(tx) }
    }

    fn sender(&self) -> Option<mpsc::Sender<MainThreadCmd>> {
        self.tx.lock().ok().map(|guard| guard.clone())
    }

    pub(crate) fn discover(&self) -> Vec<ExternalPluginDescriptor> {
        let Some(tx) = self.sender() else {
            return Vec::new();
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx
            .send(MainThreadCmd::Discover { reply: reply_tx })
            .is_err()
        {
            return Vec::new();
        }
        reply_rx.recv().unwrap_or_default()
    }

    pub(crate) fn inspect_params(
        &self,
        plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
        let tx = self
            .sender()
            .ok_or_else(|| ExternalPluginError::HostUnavailable("CLAP host unavailable".into()))?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(MainThreadCmd::InspectParams {
            plugin_id: plugin_id.to_owned(),
            reply: reply_tx,
        })
        .map_err(|_err| {
            ExternalPluginError::HostUnavailable("CLAP host thread disconnected".into())
        })?;
        reply_rx.recv().map_err(|_err| {
            ExternalPluginError::HostUnavailable("CLAP host thread dropped reply".into())
        })?
    }

    pub(crate) fn instantiate(
        &self,
        state: &ExternalPluginState,
        sample_rate_hz: f32,
        max_block_size: usize,
    ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError> {
        if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
            return Err(ExternalPluginError::InvalidId(format!(
                "invalid sample rate {sample_rate_hz}"
            )));
        }
        let tx = self
            .sender()
            .ok_or_else(|| ExternalPluginError::HostUnavailable("CLAP host unavailable".into()))?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(MainThreadCmd::Instantiate {
            state: state.clone(),
            sample_rate_hz,
            max_block_size: max_block_size.max(64),
            reply: reply_tx,
        })
        .map_err(|_err| {
            ExternalPluginError::HostUnavailable("CLAP host thread disconnected".into())
        })?;
        let activated = reply_rx.recv().map_err(|_err| {
            ExternalPluginError::HostUnavailable("CLAP host thread dropped reply".into())
        })??;

        let param_cap = MAX_PENDING_PARAM_EVENTS.max(activated.initial_params.len());
        let mut pending = Vec::with_capacity(param_cap);
        pending.extend(activated.initial_params);

        let frames = activated.max_frames;
        let total_in_ch: usize = activated.in_port_channels.iter().sum();
        let total_out_ch: usize = activated.out_port_channels.iter().sum();
        let input_buffers: Vec<Vec<Vec<f32>>> = activated
            .in_port_channels
            .iter()
            .map(|&ch| vec![vec![0.0_f32; frames]; ch])
            .collect();
        let output_buffers: Vec<Vec<Vec<f32>>> = activated
            .out_port_channels
            .iter()
            .map(|&ch| vec![vec![0.0_f32; frames]; ch])
            .collect();

        Ok(Box::new(ClapAudioProcessor {
            instance_id: activated.instance_id,
            main_tx: tx,
            processor: Some(activated.processor),
            param_map: activated.param_map,
            pending_params: pending,
            latency_samples: activated.latency_samples,
            max_frames: frames,
            input_buffers,
            output_buffers,
            input_ports: AudioPorts::with_capacity(
                total_in_ch,
                activated.in_port_channels.len().max(1),
            ),
            output_ports: AudioPorts::with_capacity(
                total_out_ch,
                activated.out_port_channels.len().max(1),
            ),
            input_events: EventBuffer::with_capacity(param_cap),
        }))
    }
}

/// Real-time CLAP audio processor running inside [`klang_dsp::ExternalPluginBridge`].
struct ClapAudioProcessor {
    instance_id: u64,
    main_tx: mpsc::Sender<MainThreadCmd>,
    processor: Option<PluginAudioProcessor<KlangClapHost>>,
    param_map: HashMap<String, ClapId>,
    pending_params: Vec<(ClapId, f64)>,
    latency_samples: usize,
    /// Fixed `max_frames_count` passed to `PluginInstance::activate`; larger blocks are chunked.
    max_frames: usize,
    /// Pre-allocated audio buffers indexed as `[port][channel][frame]`.
    input_buffers: Vec<Vec<Vec<f32>>>,
    output_buffers: Vec<Vec<Vec<f32>>>,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    input_events: EventBuffer,
}

impl fmt::Debug for ClapAudioProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClapAudioProcessor")
            .field("instance_id", &self.instance_id)
            .field("latency_samples", &self.latency_samples)
            .field("max_frames", &self.max_frames)
            .finish_non_exhaustive()
    }
}

impl ClapAudioProcessor {
    fn fill_inputs(&mut self, src_l: &[f32], src_r: &[f32], len: usize) {
        if let Some(main_in) = self.input_buffers.first_mut() {
            if main_in.len() == 1 {
                if let Some(mono) = main_in.first_mut().and_then(|b| b.get_mut(..len)) {
                    for ((dst, &l), &r) in mono.iter_mut().zip(src_l).zip(src_r) {
                        *dst = f32::midpoint(l, r);
                    }
                }
            } else {
                if let Some(in_l) = main_in.first_mut().and_then(|b| b.get_mut(..len)) {
                    in_l.copy_from_slice(src_l);
                }
                if let Some(in_r) = main_in.get_mut(1).and_then(|b| b.get_mut(..len)) {
                    in_r.copy_from_slice(src_r);
                }
                for extra in main_in.iter_mut().skip(2) {
                    if let Some(slice) = extra.get_mut(..len) {
                        slice.fill(0.0);
                    }
                }
            }
        }
        for aux_port in self.input_buffers.iter_mut().skip(1) {
            for ch in aux_port {
                if let Some(slice) = ch.get_mut(..len) {
                    slice.fill(0.0);
                }
            }
        }
        for port_bufs in &mut self.output_buffers {
            for ch in port_bufs {
                if let Some(slice) = ch.get_mut(..len) {
                    slice.fill(0.0);
                }
            }
        }
    }

    fn process_chunk(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        let len = left.len().min(right.len());
        if len == 0 || len > self.max_frames {
            return len == 0;
        }
        let (Some(src_l), Some(src_r)) = (left.get(..len), right.get(..len)) else {
            return false;
        };
        self.fill_inputs(src_l, src_r, len);

        let Some(proc) = self.processor.as_mut() else {
            return false;
        };
        if !proc.is_started() && proc.start_processing().is_err() {
            return false;
        }
        let Ok(started) = proc.as_started_mut() else {
            return false;
        };

        self.input_events.clear();
        for (param_id, value) in self.pending_params.drain(..) {
            let ev = ParamValueEvent::new(0, param_id, Pckn::match_all(), value);
            self.input_events.push(&ev);
        }

        let input_events = InputEvents::from_buffer(&self.input_events);
        let mut output_events = OutputEvents::void();

        let input_audio = self
            .input_ports
            .with_input_buffers(self.input_buffers.iter_mut().map(|port_bufs| {
                AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_input_only(
                        port_bufs
                            .iter_mut()
                            .filter_map(|b| b.get_mut(..len))
                            .map(InputChannel::variable),
                    ),
                }
            }));

        let mut output_audio =
            self.output_ports
                .with_output_buffers(self.output_buffers.iter_mut().map(|port_bufs| {
                    AudioPortBuffer {
                        latency: 0,
                        channels: AudioPortBufferType::f32_output_only(
                            port_bufs.iter_mut().filter_map(|b| b.get_mut(..len)),
                        ),
                    }
                }));

        let Ok(_status) = started.process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut output_events,
            None,
            None,
        ) else {
            return false;
        };

        if let (Some(dst_l), Some(dst_r), Some(main_out)) = (
            left.get_mut(..len),
            right.get_mut(..len),
            self.output_buffers.first(),
        ) {
            if main_out.len() == 1 {
                if let Some(mono) = main_out.first().and_then(|b| b.get(..len)) {
                    dst_l.copy_from_slice(mono);
                    dst_r.copy_from_slice(mono);
                }
            } else {
                if let Some(res_l) = main_out.first().and_then(|b| b.get(..len)) {
                    dst_l.copy_from_slice(res_l);
                }
                if let Some(res_r) = main_out.get(1).and_then(|b| b.get(..len)) {
                    dst_r.copy_from_slice(res_r);
                }
            }
        }
        true
    }
}

impl ExternalAudioProcessor for ClapAudioProcessor {
    fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {
        // CLAP's `max_frames_count` is fixed at `activate()`; `process_stereo` chunks any
        // larger caller block to `self.max_frames`.
    }

    fn reset(&mut self) {
        if let Some(proc) = self.processor.as_mut()
            && let Ok(started) = proc.as_started_mut()
        {
            started.reset();
        }
    }

    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        let len = left.len().min(right.len());
        if len == 0 {
            return true;
        }
        let chunk = self.max_frames.max(1);
        let (Some(left_slice), Some(right_slice)) = (left.get_mut(..len), right.get_mut(..len))
        else {
            return false;
        };
        for (l_chunk, r_chunk) in left_slice
            .chunks_mut(chunk)
            .zip(right_slice.chunks_mut(chunk))
        {
            if !self.process_chunk(l_chunk, r_chunk) {
                return false;
            }
        }
        true
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        let Some(&clap_id) = self.param_map.get(id) else {
            return false;
        };
        let val = f64::from(value);
        if let Some(existing) = self.pending_params.iter_mut().find(|(k, _)| *k == clap_id) {
            existing.1 = val;
            return true;
        }
        if self.pending_params.len() < self.pending_params.capacity() {
            self.pending_params.push((clap_id, val));
            true
        } else {
            false
        }
    }

    fn latency_samples(&self) -> usize {
        self.latency_samples
    }
}

impl Drop for ClapAudioProcessor {
    fn drop(&mut self) {
        if let Some(processor) = self.processor.take() {
            drop(self.main_tx.send(MainThreadCmd::Deactivate {
                instance_id: self.instance_id,
                processor,
            }));
        }
    }
}

fn run_clap_main_thread(rx: &mpsc::Receiver<MainThreadCmd>) {
    let mut next_id: u64 = 1;
    let mut instances: HashMap<u64, LiveClapInstance> = HashMap::new();

    while let Ok(cmd) = rx.recv() {
        match cmd {
            MainThreadCmd::Discover { reply } => {
                let found = discover_clap_bundles(&default_clap_paths());
                drop(reply.send(found));
            }
            MainThreadCmd::InspectParams { plugin_id, reply } => {
                let res = inspect_clap_params(&plugin_id);
                drop(reply.send(res));
            }
            MainThreadCmd::Instantiate {
                state,
                sample_rate_hz,
                max_block_size,
                reply,
            } => {
                let id = next_id;
                next_id = next_id.saturating_add(1);
                let res = instantiate_clap(id, &state, sample_rate_hz, max_block_size);
                match res {
                    Ok((live, activated)) => {
                        instances.insert(id, live);
                        drop(reply.send(Ok(activated)));
                    }
                    Err(err) => {
                        drop(reply.send(Err(err)));
                    }
                }
            }
            MainThreadCmd::Deactivate {
                instance_id,
                processor,
            } => {
                let stopped = match processor {
                    PluginAudioProcessor::Started(started) => started.stop_processing(),
                    PluginAudioProcessor::Stopped(stopped) => stopped,
                };
                if let Some(mut live) = instances.remove(&instance_id) {
                    live.instance.deactivate(stopped);
                    drop(live);
                }
            }
        }
    }
}

fn host_info() -> Result<HostInfo, ExternalPluginError> {
    HostInfo::new(
        "Klang",
        "Klang Audio",
        "https://github.com/flyewic/klang",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|err| ExternalPluginError::LoadFailed(format!("failed to build CLAP HostInfo: {err}")))
}

#[expect(
    unsafe_code,
    reason = "clack-host PluginEntry::load loads a native .clap dynamic library"
)]
fn load_clap_entry(path: &Path) -> Result<PluginEntry, ExternalPluginError> {
    // SAFETY: `path` points to an installed `.clap` dynamic library discovered in a standard
    // CLAP plugin directory.
    unsafe { PluginEntry::load(path) }.map_err(|err| {
        ExternalPluginError::LoadFailed(format!(
            "failed to load CLAP bundle {}: {err}",
            path.display()
        ))
    })
}

fn collect_clap_bundle_paths(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut visited = HashSet::new();
    for root in dirs {
        if root.is_dir() {
            walk_clap_dir(root, 0, &mut visited, &mut found);
        }
    }
    found.sort();
    found
}

fn walk_clap_dir(dir: &Path, depth: usize, visited: &mut HashSet<PathBuf>, out: &mut Vec<PathBuf>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_err| dir.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_clap = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("clap"));
        if is_clap {
            out.push(path);
        } else if path.is_dir() {
            walk_clap_dir(&path, depth + 1, visited, out);
        }
    }
}

fn discover_clap_bundles(dirs: &[PathBuf]) -> Vec<ExternalPluginDescriptor> {
    let mut descriptors = Vec::new();
    let mut seen_ids = HashSet::new();
    for path in collect_clap_bundle_paths(dirs) {
        let Ok(entry) = load_clap_entry(&path) else {
            continue;
        };
        let Some(factory) = entry.get_plugin_factory() else {
            continue;
        };
        for desc in factory.plugin_descriptors() {
            let Some(id_str) = desc.id().and_then(|s| s.to_str().ok()) else {
                continue;
            };
            if !seen_ids.insert(id_str.to_owned()) {
                continue;
            }
            let name = desc
                .name()
                .and_then(|s| s.to_str().ok())
                .unwrap_or(id_str)
                .to_owned();
            let vendor = desc
                .vendor()
                .and_then(|s| s.to_str().ok())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let version = desc
                .version()
                .and_then(|s| s.to_str().ok())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            descriptors.push(ExternalPluginDescriptor {
                id: id_str.to_owned(),
                name,
                format: ExternalPluginFormat::Clap,
                bundle_path: path.clone(),
                vendor,
                version,
            });
        }
    }
    descriptors.sort_by(|a, b| a.id.cmp(&b.id));
    descriptors
}

fn find_clap_bundle_for_id(plugin_id: &str) -> Result<(PluginEntry, CString), ExternalPluginError> {
    let target_cstr = CString::new(plugin_id).map_err(|_err| {
        ExternalPluginError::InvalidId(format!("CLAP plugin ID contains NUL byte: {plugin_id}"))
    })?;
    for path in collect_clap_bundle_paths(&default_clap_paths()) {
        let Ok(entry) = load_clap_entry(&path) else {
            continue;
        };
        let Some(factory) = entry.get_plugin_factory() else {
            continue;
        };
        if factory
            .plugin_descriptors()
            .any(|d| d.id() == Some(target_cstr.as_c_str()))
        {
            return Ok((entry, target_cstr));
        }
    }
    Err(ExternalPluginError::NotFound(format!(
        "CLAP plugin not found: {plugin_id}"
    )))
}

fn inspect_clap_params(
    plugin_id: &str,
) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
    let (entry, id_cstr) = find_clap_bundle_for_id(plugin_id)?;
    let info = host_info()?;
    let mut instance = PluginInstance::<KlangClapHost>::new(
        |()| KlangHostShared,
        |_| KlangHostMainThread,
        &entry,
        id_cstr.as_c_str(),
        &info,
    )
    .map_err(|err| {
        ExternalPluginError::LoadFailed(format!(
            "failed to create CLAP instance {plugin_id}: {err}"
        ))
    })?;

    let handle = instance.plugin_handle();
    let Some(params_ext) = handle.get_extension::<PluginParams>() else {
        return Ok(Vec::new());
    };
    let count = params_ext.count(&handle);
    let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    let mut buf = ParamInfoBuffer::new();
    for idx in 0..count {
        let Some(param_info) = params_ext.get_info(&handle, idx, &mut buf) else {
            continue;
        };
        let current = params_ext
            .get_value(&handle, param_info.id)
            .unwrap_or(param_info.default_value);
        let is_stepped = param_info.flags.contains(ParamInfoFlags::IS_STEPPED);
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "CLAP parameter bounds are f64 while protocol descriptors use f32"
        )]
        let (min, max, default, current) = (
            param_info.min_value as f32,
            param_info.max_value as f32,
            param_info.default_value as f32,
            current as f32,
        );
        let is_toggle = is_stepped && (max - min - 1.0).abs() < f32::EPSILON;
        out.push(ExternalParamDescriptor {
            id: param_info.id.get().to_string(),
            name: String::from_utf8_lossy(param_info.name).into_owned(),
            min,
            max,
            default,
            current,
            is_toggle,
            is_stepped,
            unit: None,
        });
    }
    Ok(out)
}

fn query_audio_port_layout(
    handle: PluginMainThreadHandle<'_>,
    plugin_id: &str,
) -> Result<(Vec<usize>, Vec<usize>), ExternalPluginError> {
    let Some(audio_ports) = handle.get_extension::<PluginAudioPorts>() else {
        return Ok((vec![2], vec![2]));
    };
    let mut buf = AudioPortInfoBuffer::new();
    let in_count = audio_ports.count(&handle, true);
    let out_count = audio_ports.count(&handle, false);
    if in_count == 0 || out_count == 0 {
        return Err(ExternalPluginError::LoadFailed(format!(
            "CLAP plugin {plugin_id} has unsupported audio ports ({in_count} in, {out_count} out)"
        )));
    }
    let mut in_channels = Vec::new();
    for idx in 0..in_count.min(u32::try_from(MAX_AUDIO_PORTS).unwrap_or(8)) {
        if let Some(port) = audio_ports.get(&handle, idx, true, &mut buf) {
            let ch = usize::try_from(port.channel_count).unwrap_or(2).max(1);
            in_channels.push(ch);
        }
    }
    let mut out_channels = Vec::new();
    for idx in 0..out_count.min(u32::try_from(MAX_AUDIO_PORTS).unwrap_or(8)) {
        if let Some(port) = audio_ports.get(&handle, idx, false, &mut buf) {
            let ch = usize::try_from(port.channel_count).unwrap_or(2).max(1);
            out_channels.push(ch);
        }
    }
    if in_channels.is_empty() || out_channels.is_empty() {
        return Err(ExternalPluginError::LoadFailed(format!(
            "CLAP plugin {plugin_id} reported no usable audio port channels"
        )));
    }
    Ok((in_channels, out_channels))
}

fn instantiate_clap(
    instance_id: u64,
    state: &ExternalPluginState,
    sample_rate_hz: f32,
    max_block_size: usize,
) -> Result<(LiveClapInstance, ActivatedClap), ExternalPluginError> {
    let (entry, id_cstr) = find_clap_bundle_for_id(&state.plugin_id)?;
    let info = host_info()?;
    let mut instance = PluginInstance::<KlangClapHost>::new(
        |()| KlangHostShared,
        |_| KlangHostMainThread,
        &entry,
        id_cstr.as_c_str(),
        &info,
    )
    .map_err(|err| {
        ExternalPluginError::LoadFailed(format!(
            "failed to create CLAP instance {}: {err}",
            state.plugin_id
        ))
    })?;

    let mut param_map = HashMap::new();
    let mut initial_params = Vec::new();
    let mut latency_samples = 0_usize;

    let (in_port_channels, out_port_channels) = {
        let handle = instance.plugin_handle();
        let layout = query_audio_port_layout(handle, &state.plugin_id)?;

        if let Some(blob_b64) = &state.state_blob_b64
            && let Some(state_ext) = handle.get_extension::<PluginState>()
        {
            let bytes = BASE64.decode(blob_b64.as_bytes()).map_err(|err| {
                ExternalPluginError::LoadFailed(format!("invalid base64 CLAP state blob: {err}"))
            })?;
            let mut cursor = Cursor::new(bytes);
            if let Err(err) = state_ext.load(&handle, &mut cursor) {
                warn!(
                    plugin = %state.plugin_id,
                    error = %err,
                    "failed to restore CLAP state blob"
                );
            }
        }

        if let Some(params_ext) = handle.get_extension::<PluginParams>() {
            let count = params_ext.count(&handle);
            let mut buf = ParamInfoBuffer::new();
            for idx in 0..count {
                if let Some(pinfo) = params_ext.get_info(&handle, idx, &mut buf) {
                    let param_key = pinfo.id.get().to_string();
                    let name_str = String::from_utf8_lossy(pinfo.name).into_owned();
                    param_map.insert(param_key, pinfo.id);
                    if !name_str.is_empty() {
                        param_map.entry(name_str).or_insert(pinfo.id);
                    }
                }
            }
        }
        layout
    };

    for (key, &val) in &state.parameters {
        if val.is_finite()
            && let Some(&clap_id) = param_map.get(key)
        {
            initial_params.push((clap_id, f64::from(val)));
        }
    }

    let max_frames = u32::try_from(max_block_size.max(64)).unwrap_or(4096);
    let config = PluginAudioConfiguration {
        sample_rate: f64::from(sample_rate_hz),
        min_frames_count: 1,
        max_frames_count: max_frames,
    };
    let stopped = instance.activate(|_, _| (), config).map_err(|err| {
        ExternalPluginError::LoadFailed(format!(
            "failed to activate CLAP plugin {}: {err}",
            state.plugin_id
        ))
    })?;

    {
        let handle = instance.plugin_handle();
        if let Some(latency_ext) = handle.get_extension::<PluginLatency>() {
            latency_samples = usize::try_from(latency_ext.get(&handle)).unwrap_or(0);
        }
    }

    let processor: PluginAudioProcessor<KlangClapHost> = stopped.into();
    let live = LiveClapInstance {
        instance,
        _entry: entry,
    };
    let activated = ActivatedClap {
        instance_id,
        processor,
        param_map,
        latency_samples,
        max_frames: usize::try_from(max_frames).unwrap_or(max_block_size.max(64)),
        in_port_channels,
        out_port_channels,
        initial_params,
    };
    Ok((live, activated))
}
