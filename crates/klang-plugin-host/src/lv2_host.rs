//! Native LV2 audio plugin host built on `livi` (safe Rust wrapper over `lilv`).
//!
//! `livi` handles LV2 discovery, `urid:map`, `options`, `buf-size`, `worker:schedule`, control
//! ports, and the `state` extension. [`Lv2Host`] runs a background worker thread that polls
//! active `livi::WorkerManager`s off the real-time thread, while [`Lv2AudioProcessor`] wraps a
//! `livi::Instance` with pre-allocated stereo audio/atom/CV scratch buffers so `process_stereo`
//! runs with zero allocations on PipeWire's real-time thread.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use klang_dsp::{
    ExternalAudioProcessor, ExternalParamDescriptor, ExternalPluginDescriptor, ExternalPluginError,
    ExternalPluginFormat, ExternalPluginState,
};
use livi::event::LV2AtomSequence;
use livi::{
    EmptyPortConnections, FeaturesBuilder, Instance, PortIndex, PortType, WorkerManager, World,
};
use tracing::warn;

const DEFAULT_ATOM_CAPACITY: usize = 4096;
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Native LV2 plugin host backed by `livi` with an off-RT background worker thread.
pub(crate) struct Lv2Host {
    workers: Arc<Mutex<Vec<Arc<WorkerManager>>>>,
}

impl fmt::Debug for Lv2Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lv2Host").finish_non_exhaustive()
    }
}

impl Lv2Host {
    pub(crate) fn new() -> Self {
        let workers: Arc<Mutex<Vec<Arc<WorkerManager>>>> = Arc::new(Mutex::new(Vec::new()));
        let bg = Arc::clone(&workers);
        let spawn_res = thread::Builder::new()
            .name("klang-lv2-worker".to_owned())
            .spawn(move || run_lv2_worker_thread(&bg));
        if let Err(err) = spawn_res {
            warn!(error = %err, "failed to spawn LV2 worker thread");
        }
        Self { workers }
    }

    pub(crate) fn discover() -> Vec<ExternalPluginDescriptor> {
        let world = World::new();
        let mut out = Vec::new();
        for plugin in world.iter_plugins() {
            let counts = plugin.port_counts();
            if counts.audio_inputs == 0 || counts.audio_outputs == 0 {
                continue;
            }
            let uri = plugin.uri();
            let name = plugin.name();
            let bundle_path = plugin
                .raw()
                .bundle_uri()
                .path()
                .map_or_default(|(path, _host)| PathBuf::from(path));
            let vendor = plugin
                .raw()
                .author_name()
                .and_then(|n| n.as_str().map(ToOwned::to_owned))
                .filter(|s| !s.is_empty());
            out.push(ExternalPluginDescriptor {
                id: uri,
                name,
                format: ExternalPluginFormat::Lv2,
                bundle_path,
                vendor,
                version: None,
            });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub(crate) fn inspect_params(
        plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
        let world = World::new();
        let plugin = world.plugin_by_uri(plugin_id).ok_or_else(|| {
            ExternalPluginError::NotFound(format!("LV2 plugin not found: {plugin_id}"))
        })?;
        let mut out = Vec::new();
        for port in plugin.ports_with_type(PortType::ControlInput) {
            let min = port.min_value.unwrap_or(0.0);
            let max = port.max_value.unwrap_or(1.0);
            let default = port.default_value;
            out.push(ExternalParamDescriptor {
                id: port.symbol,
                name: port.name,
                min,
                max,
                default,
                current: default,
                is_toggle: false,
                is_stepped: false,
                unit: None,
            });
        }
        Ok(out)
    }

    #[expect(
        unsafe_code,
        reason = "livi::Plugin::instantiate loads and initializes a native LV2 shared library"
    )]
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
        let world = World::new();
        let plugin = world.plugin_by_uri(&state.plugin_id).ok_or_else(|| {
            ExternalPluginError::NotFound(format!("LV2 plugin not found: {}", state.plugin_id))
        })?;

        let counts = plugin.port_counts();
        if counts.audio_inputs == 0 || counts.audio_outputs == 0 {
            return Err(ExternalPluginError::LoadFailed(format!(
                "LV2 plugin {} has unsupported audio ports ({} in, {} out)",
                state.plugin_id, counts.audio_inputs, counts.audio_outputs
            )));
        }

        let max_frames = max_block_size.max(64);
        let features = world
            .try_build_features(FeaturesBuilder {
                min_block_length: 1,
                max_block_length: max_frames,
            })
            .map_err(|err| {
                ExternalPluginError::LoadFailed(format!("failed to build LV2 features: {err}"))
            })?;

        let mut control_map = HashMap::new();
        for port in plugin.ports_with_type(PortType::ControlInput) {
            control_map.insert(port.symbol.clone(), port.index);
            control_map
                .entry(port.index.0.to_string())
                .or_insert(port.index);
        }

        // SAFETY: `plugin` was discovered and validated by `livi::World` against supported
        // LV2 features and port types; `sample_rate_hz` was validated finite and positive above.
        let mut instance =
            unsafe { plugin.instantiate(Arc::clone(&features), f64::from(sample_rate_hz)) }
                .map_err(|err| {
                    ExternalPluginError::LoadFailed(format!(
                        "failed to instantiate LV2 plugin {}: {err}",
                        state.plugin_id
                    ))
                })?;

        let wm = features.worker_manager();
        if wm.workers_count() > 0
            && let Ok(mut list) = self.workers.lock()
        {
            list.push(Arc::clone(wm));
        }

        if let Some(blob_b64) = &state.state_blob_b64 {
            restore_lv2_state(&world, &features, &mut instance, &state.plugin_id, blob_b64);
        }

        for (key, &val) in &state.parameters {
            if val.is_finite()
                && let Some(&port_idx) = control_map.get(key)
            {
                instance.set_control_input(port_idx, val);
            }
        }

        let audio_in_bufs = vec![vec![0.0_f32; max_frames]; counts.audio_inputs];
        let audio_out_bufs = vec![vec![0.0_f32; max_frames]; counts.audio_outputs];
        let cv_in_bufs = vec![vec![0.0_f32; max_frames]; counts.cv_inputs];
        let cv_out_bufs = vec![vec![0.0_f32; max_frames]; counts.cv_outputs];
        let atom_in_bufs = (0..counts.atom_sequence_inputs)
            .map(|_| LV2AtomSequence::new(&features, DEFAULT_ATOM_CAPACITY))
            .collect();
        let atom_out_bufs = (0..counts.atom_sequence_outputs)
            .map(|_| LV2AtomSequence::new(&features, DEFAULT_ATOM_CAPACITY))
            .collect();

        Ok(Box::new(Lv2AudioProcessor {
            instance,
            control_map,
            max_frames,
            audio_in_bufs,
            audio_out_bufs,
            cv_in_bufs,
            cv_out_bufs,
            atom_in_bufs,
            atom_out_bufs,
        }))
    }
}

fn restore_lv2_state(
    world: &World,
    features: &Arc<livi::Features>,
    instance: &mut Instance,
    plugin_id: &str,
    blob_b64: &str,
) {
    let Some(turtle_state) = BASE64
        .decode(blob_b64.as_bytes())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        warn!(plugin = %plugin_id, "LV2 state_blob_b64 is not valid UTF-8 base64");
        return;
    };
    match world.state_from_string(features, &turtle_state) {
        Ok(lv2_state) => {
            if let Err(err) = instance.restore_state(&lv2_state) {
                warn!(plugin = %plugin_id, error = %err, "failed to restore LV2 plugin state");
            }
        }
        Err(err) => {
            warn!(plugin = %plugin_id, error = %err, "failed to parse LV2 plugin state string");
        }
    }
}

fn run_lv2_worker_thread(workers: &Arc<Mutex<Vec<Arc<WorkerManager>>>>) {
    loop {
        thread::sleep(WORKER_POLL_INTERVAL);
        let active: Vec<Arc<WorkerManager>> = match workers.lock() {
            Ok(mut list) => {
                list.retain(|wm| wm.workers_count() > 0);
                list.iter().map(Arc::clone).collect()
            }
            Err(_poisoned) => break,
        };
        for wm in active {
            wm.run_workers();
        }
    }
}

struct Lv2AudioProcessor {
    instance: Instance,
    control_map: HashMap<String, PortIndex>,
    /// Fixed `max_block_length` configured in `livi::Features`; larger blocks are chunked.
    max_frames: usize,
    audio_in_bufs: Vec<Vec<f32>>,
    audio_out_bufs: Vec<Vec<f32>>,
    cv_in_bufs: Vec<Vec<f32>>,
    cv_out_bufs: Vec<Vec<f32>>,
    atom_in_bufs: Vec<LV2AtomSequence>,
    atom_out_bufs: Vec<LV2AtomSequence>,
}

impl fmt::Debug for Lv2AudioProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lv2AudioProcessor")
            .field("audio_inputs", &self.audio_in_bufs.len())
            .field("audio_outputs", &self.audio_out_bufs.len())
            .field("max_frames", &self.max_frames)
            .finish_non_exhaustive()
    }
}

impl Lv2AudioProcessor {
    #[expect(
        unsafe_code,
        reason = "livi::Instance::run executes the native LV2 plugin process callback"
    )]
    fn process_chunk(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        let len = left.len().min(right.len());
        if len == 0 || len > self.max_frames {
            return len == 0;
        }
        let (Some(src_l), Some(src_r)) = (left.get(..len), right.get(..len)) else {
            return false;
        };

        if self.audio_in_bufs.len() == 1 {
            if let Some(mono) = self
                .audio_in_bufs
                .first_mut()
                .and_then(|b| b.get_mut(..len))
            {
                for ((dst, &l), &r) in mono.iter_mut().zip(src_l).zip(src_r) {
                    *dst = f32::midpoint(l, r);
                }
            }
        } else {
            if let Some(in_l) = self
                .audio_in_bufs
                .first_mut()
                .and_then(|b| b.get_mut(..len))
            {
                in_l.copy_from_slice(src_l);
            }
            if let Some(in_r) = self.audio_in_bufs.get_mut(1).and_then(|b| b.get_mut(..len)) {
                in_r.copy_from_slice(src_r);
            }
            for extra in self.audio_in_bufs.iter_mut().skip(2) {
                if let Some(slice) = extra.get_mut(..len) {
                    slice.fill(0.0);
                }
            }
        }

        for out in &mut self.audio_out_bufs {
            if let Some(slice) = out.get_mut(..len) {
                slice.fill(0.0);
            }
        }

        let ports = EmptyPortConnections::new()
            .with_audio_inputs(self.audio_in_bufs.iter().map(Vec::as_slice))
            .with_audio_outputs(self.audio_out_bufs.iter_mut().map(Vec::as_mut_slice))
            .with_atom_sequence_inputs(self.atom_in_bufs.iter())
            .with_atom_sequence_outputs(self.atom_out_bufs.iter_mut())
            .with_cv_inputs(self.cv_in_bufs.iter().map(Vec::as_slice))
            .with_cv_outputs(self.cv_out_bufs.iter_mut().map(Vec::as_mut_slice));

        // SAFETY: All pre-allocated port buffers have length >= `len` (<= `self.max_frames`)
        // and match the instance's port counts validated during instantiation.
        if unsafe { self.instance.run(len, ports) }.is_err() {
            return false;
        }

        if let (Some(dst_l), Some(dst_r)) = (left.get_mut(..len), right.get_mut(..len)) {
            if self.audio_out_bufs.len() == 1 {
                if let Some(mono) = self.audio_out_bufs.first().and_then(|b| b.get(..len)) {
                    dst_l.copy_from_slice(mono);
                    dst_r.copy_from_slice(mono);
                }
            } else {
                if let Some(out_l) = self.audio_out_bufs.first().and_then(|b| b.get(..len)) {
                    dst_l.copy_from_slice(out_l);
                }
                if let Some(out_r) = self.audio_out_bufs.get(1).and_then(|b| b.get(..len)) {
                    dst_r.copy_from_slice(out_r);
                }
            }
        }
        true
    }
}

impl ExternalAudioProcessor for Lv2AudioProcessor {
    fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {
        // LV2 `max_block_length` is fixed at instantiation; `process_stereo` chunks larger blocks.
    }

    fn reset(&mut self) {
        for buf in self
            .audio_in_bufs
            .iter_mut()
            .chain(self.audio_out_bufs.iter_mut())
        {
            buf.fill(0.0);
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
        let Some(&port_idx) = self.control_map.get(id) else {
            return false;
        };
        self.instance.set_control_input(port_idx, value).is_some()
    }
}
