//! Headless `KlangEngine` composing PipeWire, config persistence, RPC dispatch, and undo/redo.

mod autoeq;
mod config_rpc;
mod convert;
mod devices_rpc;
mod dispatch;
mod dsp_runtime;
#[cfg(test)]
pub(crate) use dsp_runtime::PW_ECHO_WINDOW;
mod history;
mod ops;
mod query;
mod reconcile;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use klang_config::{ConfigError, ConfigStore, DevicesConfig, GlobalConfig, ResumeState};
use klang_dsp::{ExternalPluginHost, PassthroughPluginHost, SidechainEnvelopeBus};
use klang_protocol::{
    ClientSource, Decibels, DspEffectParams, DspSlot, EventNotification, NodeId, Revision,
    RpcError, RpcErrorCode, RpcRequest, RpcResponse, VirtualNodeInfo,
};
use klang_pw::{MediaClass, NodeId as PwNodeId, PipeWireBackend};
use serde_json::Value;
use tracing::warn;

use crate::state::{EngineState, HistoryStack, StreamTargetRecord};
use crate::telemetry::TelemetryHub;
use convert::map_cfg_err;
pub use dispatch::{inspect_external_dsp_plugin_params, list_external_dsp_plugins};
use dsp_runtime::{DeviceDsp, ManagedNodeDsp};

/// Per-transaction touch log capturing only the PipeWire streams and hardware devices
/// actually modified during a single `mutate` or `history.batch` call.
#[derive(Debug, Default)]
pub(super) struct TxTouchLog {
    pub(super) before_streams: BTreeMap<NodeId, StreamTargetRecord>,
    pub(super) after_streams: BTreeMap<NodeId, StreamTargetRecord>,
    pub(super) before_hw: BTreeMap<NodeId, (Decibels, bool)>,
    pub(super) after_hw: BTreeMap<NodeId, (Decibels, bool)>,
}

impl TxTouchLog {
    pub(super) fn clear(&mut self) {
        self.before_streams.clear();
        self.after_streams.clear();
        self.before_hw.clear();
        self.after_hw.clear();
    }
}

/// Policy for handling gains above the configured safety ceiling when loading a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GainCeilingPolicy {
    /// Reject the profile with [`RpcErrorCode::SAFETY_LIMIT`] (used by `profile.load`).
    Reject,
    /// Clamp gains down to the configured ceiling (used on daemon startup).
    Clamp,
}

/// Error-handling mode during PipeWire state reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReconcileErrorMode {
    /// Propagate PipeWire node creation errors (used by `profile.load`).
    Strict,
    /// Best-effort reconciliation (used during undo, redo, rollback, and startup).
    BestEffort,
}

/// Resolved target for `mixer.set_gain` and `mixer.set_mute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MixerTarget {
    /// Index into `self.state.virtual_nodes`.
    Virtual(usize),
    /// Non-virtual PipeWire node ID.
    Hardware(NodeId),
}

/// Active TTL-bounded profile override lease held by an external client (e.g. `klang profile hold` or `klang profile watch`).
#[derive(Debug, Clone)]
pub(super) struct ProfileLease {
    pub(super) token: String,
    pub(super) profile: String,
    pub(super) owner: String,
    pub(super) priority: i32,
    pub(super) ttl_secs: u64,
    pub(super) expires_at: Instant,
    pub(super) seq: u64,
}

/// Active hidden per-send trim node applying non-unity `gain_db` on a virtual send.
#[derive(Debug)]
pub(super) struct SendTrimNode {
    pub(super) node_id: PwNodeId,
    pub(super) src_id: PwNodeId,
    pub(super) dest_id: PwNodeId,
    pub(super) controller: klang_dsp::DspNodeController,
    pub(super) last_gain_db: f32,
    pub(super) last_sample_rate_hz: f32,
}

/// Output of handling a single JSON-RPC 2.0 request.
#[derive(Debug)]
pub struct DispatchOutcome {
    /// JSON-RPC response to send back to the requesting client.
    pub response: RpcResponse,
    /// Push event deltas to broadcast to subscribed clients.
    pub events: Vec<EventNotification>,
}

/// Authoritative headless daemon engine for `klangd`.
#[derive(Debug)]
pub struct KlangEngine {
    pub(super) backend: Box<dyn PipeWireBackend>,
    pub(super) store: ConfigStore,
    pub(super) global: GlobalConfig,
    pub(super) devices: DevicesConfig,
    pub(super) state: EngineState,
    pub(super) revision: Revision,
    pub(super) history: HistoryStack,
    pub(super) tx_log: TxTouchLog,
    dsp_nodes: HashMap<NodeId, ManagedNodeDsp>,
    /// Attached device FX processors, by device `node.name`.
    device_dsp: HashMap<String, DeviceDsp>,
    /// Passive input-only telemetry taps on hardware devices without Device FX, by `NodeId`.
    passive_taps: HashMap<NodeId, dsp_runtime::PassiveTapDsp>,
    /// Active PipeWire links maintained for virtual-node `sends`, keyed by
    /// `(virtual_node_id, destination_key)` -> `(src_pw_id, dest_pw_id)`.
    pub(super) managed_send_links: HashMap<(String, String), (PwNodeId, PwNodeId)>,
    /// Active hidden per-send trim nodes for non-unity `gain_db` sends.
    pub(super) managed_send_trims: HashMap<(String, String), SendTrimNode>,
    /// Sends whose trim node creation/linking failed, retried only after the next committed change.
    pub(super) failed_send_trims: HashSet<(String, String)>,
    /// `(node.name, node ID)` device inserts that failed to attach; retried only after the next
    /// committed change or when the device reappears under a new ID.
    failed_device_inserts: HashSet<(String, NodeId)>,
    /// Cached PipeWire sample rate for DSP sync (refreshed whenever a snapshot is fetched).
    dsp_sample_rate_hz: f32,
    /// Largest block size any DSP chain has been prepared for. It never shrinks, so a
    /// processor's first-reported block size fits every chain it later receives.
    dsp_block_frames: usize,
    pub(super) plugin_host: Arc<dyn ExternalPluginHost>,
    telemetry: Arc<TelemetryHub>,
    next_rule_seq: u64,
    next_slot_seq: u64,
    /// Whether in-memory profile state has unsaved changes pending auto-save.
    pub(super) dirty_profile: bool,
    /// Whether `self.global` (`config.toml`) has unsaved changes pending auto-save.
    pub(super) dirty_global: bool,
    /// Timestamp of the last mutation that dirtied profile or global state (for debouncing).
    pub(super) last_dirty_at: Option<Instant>,
    /// Active TTL-bounded profile override leases (highest priority wins).
    pub(super) profile_leases: Vec<ProfileLease>,
    /// Live state snapshotted before the first active profile lease was acquired so releasing
    /// or expiring the last lease restores unsaved edits and pre-lease profile state.
    pub(super) lease_base_state: Option<EngineState>,
    /// Monotonic sequence counter for profile lease tokens and tie-breaking.
    pub(super) next_lease_seq: u64,
    /// Shared wait-free sidechain envelope buses keyed by virtual node ID or hardware `node.name`.
    pub(super) sidechain_buses: HashMap<String, SidechainEnvelopeBus>,
    /// Optional EasyEffects root override used only by headless tests.
    #[cfg(test)]
    pub(super) easyeffects_roots_override: Option<Vec<std::path::PathBuf>>,
}

/// Minimum idle window after the latest mutation before periodic auto-save writes to disk.
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_secs(1);

impl KlangEngine {
    /// Initializes a [`KlangEngine`] backed by `backend` and `store`.
    ///
    /// Loads `config.toml` (falling back to defaults if absent) and, if the configured
    /// `default_profile` exists on disk, loads and reconciles it into PipeWire.
    pub fn new(backend: Box<dyn PipeWireBackend>, store: ConfigStore) -> Self {
        Self::with_plugin_host(backend, store, Arc::new(PassthroughPluginHost))
    }

    /// Initializes a [`KlangEngine`] with a custom [`ExternalPluginHost`] (e.g. native CLAP/LV2).
    pub fn with_plugin_host(
        backend: Box<dyn PipeWireBackend>,
        store: ConfigStore,
        plugin_host: Arc<dyn ExternalPluginHost>,
    ) -> Self {
        let mut engine = Self::init_empty(backend, store, plugin_host);
        engine.load_default_profile();
        drop(engine.sync_all_virtual_dsp());
        engine
    }

    /// Loads `global.default_profile` if it exists on disk (best effort, gains clamped).
    fn load_default_profile(&mut self) {
        let default_profile = self.global.default_profile.clone();
        if let Ok(profile) = self.store.load_profile(&default_profile) {
            drop(self.apply_profile_config(
                Some(default_profile),
                &profile,
                GainCeilingPolicy::Clamp,
            ));
        }
    }

    /// Initializes a [`KlangEngine`] from live state handed over by a restarting daemon.
    ///
    /// Restores the topology and active profile name from `resume` (including edits that were
    /// never saved) without marking anything dirty. If the hand-over can't be applied, falls back
    /// to `global.default_profile` like [`Self::with_plugin_host`]. The returned flag is `true`
    /// when the hand-over was restored.
    pub fn with_resume_state_and_host(
        backend: Box<dyn PipeWireBackend>,
        store: ConfigStore,
        resume: &ResumeState,
        plugin_host: Arc<dyn ExternalPluginHost>,
    ) -> (Self, bool) {
        let mut engine = Self::init_empty(backend, store, plugin_host);
        let restored = match engine.apply_profile_config(
            resume.active_profile.clone(),
            &resume.profile,
            GainCeilingPolicy::Clamp,
        ) {
            Ok(()) => true,
            Err(err) => {
                warn!(error = %err.message, "could not restore handed-over state; loading the default profile");
                engine.load_default_profile();
                false
            }
        };
        drop(engine.sync_all_virtual_dsp());
        (engine, restored)
    }

    /// Captures live state for a `system.restart` hand-over.
    ///
    /// While profile leases are active this exports the pre-lease state, since lease holders
    /// reacquire their leases against the next daemon.
    ///
    /// # Errors
    /// Returns [`RpcError`] if a DSP slot can't be converted to its config form.
    pub fn export_resume_state(&self) -> Result<ResumeState, RpcError> {
        let base = self.lease_base_state.as_ref().unwrap_or(&self.state);
        let profile = reconcile::profile_config_from_state(base)?;
        Ok(ResumeState::new(
            env!("CARGO_PKG_VERSION"),
            base.active_profile.clone(),
            profile,
        ))
    }

    /// Initializes a [`KlangEngine`] with an optional explicit startup profile override.
    ///
    /// When `startup_profile` is `Some(name)`, `global.default_profile` is skipped and `name`
    /// must exist and reconcile cleanly. When `None`, behaves identically to [`Self::new`].
    ///
    /// # Errors
    /// Returns [`RpcError`] if an explicit `startup_profile` cannot be loaded or reconciled.
    pub fn with_startup_profile(
        backend: Box<dyn PipeWireBackend>,
        store: ConfigStore,
        startup_profile: Option<&str>,
    ) -> Result<Self, RpcError> {
        Self::with_startup_profile_and_host(
            backend,
            store,
            startup_profile,
            Arc::new(PassthroughPluginHost),
        )
    }

    /// Initializes a [`KlangEngine`] with an optional startup profile and custom
    /// [`ExternalPluginHost`].
    ///
    /// # Errors
    /// Returns [`RpcError`] if an explicit `startup_profile` cannot be loaded or reconciled.
    pub fn with_startup_profile_and_host(
        backend: Box<dyn PipeWireBackend>,
        store: ConfigStore,
        startup_profile: Option<&str>,
        plugin_host: Arc<dyn ExternalPluginHost>,
    ) -> Result<Self, RpcError> {
        let Some(name) = startup_profile else {
            return Ok(Self::with_plugin_host(backend, store, plugin_host));
        };
        let mut engine = Self::init_empty(backend, store, plugin_host);
        let profile = engine.store.load_profile(name).map_err(map_cfg_err)?;
        engine.apply_profile_config(Some(name.to_owned()), &profile, GainCeilingPolicy::Clamp)?;
        drop(engine.sync_all_virtual_dsp());
        Ok(engine)
    }

    fn init_empty(
        backend: Box<dyn PipeWireBackend>,
        store: ConfigStore,
        plugin_host: Arc<dyn ExternalPluginHost>,
    ) -> Self {
        let global = store.load_global().unwrap_or_default();
        let devices = store.load_devices().unwrap_or_default();
        let history = HistoryStack::new(global.undo_limit);
        Self {
            backend,
            store,
            global,
            devices,
            state: EngineState::default(),
            revision: Revision::default(),
            history,
            tx_log: TxTouchLog::default(),
            dsp_nodes: HashMap::new(),
            device_dsp: HashMap::new(),
            passive_taps: HashMap::new(),
            managed_send_links: HashMap::new(),
            managed_send_trims: HashMap::new(),
            failed_send_trims: HashSet::new(),
            failed_device_inserts: HashSet::new(),
            dsp_sample_rate_hz: {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "DEFAULT_SAMPLE_RATE_HZ (48_000) is exact in f32"
                )]
                {
                    klang_dsp::DEFAULT_SAMPLE_RATE_HZ as f32
                }
            },
            dsp_block_frames: klang_dsp::DEFAULT_MAX_BLOCK_SIZE,
            plugin_host,
            telemetry: Arc::new(TelemetryHub::new()),
            next_rule_seq: 1,
            next_slot_seq: 1,
            dirty_profile: false,
            dirty_global: false,
            last_dirty_at: None,
            profile_leases: Vec::new(),
            lease_base_state: None,
            next_lease_seq: 1,
            sidechain_buses: HashMap::new(),
            #[cfg(test)]
            easyeffects_roots_override: None,
        }
    }

    /// Returns the shared wait-free [`TelemetryHub`] serving meters and on-demand FFT bins.
    pub fn telemetry_hub(&self) -> Arc<TelemetryHub> {
        Arc::clone(&self.telemetry)
    }

    #[cfg(test)]
    pub(crate) fn manual_stream_override_count(&self) -> usize {
        self.state.manual_stream_overrides.len()
    }

    #[cfg(test)]
    pub(crate) fn device_dsp_channels(&self, device_name: &str) -> Option<usize> {
        self.device_dsp.get(device_name).map(|entry| entry.channels)
    }

    /// Pumps one stereo audio block through a virtual node's inline DSP chain (for headless
    /// mock tests; no-op on live PipeWire).
    ///
    /// # Errors
    /// Returns [`RpcError`] if `node_id` is unknown in the backend.
    pub fn pump_mock_audio(
        &mut self,
        node_id: NodeId,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), RpcError> {
        self.backend
            .pump_audio(PwNodeId(node_id.0), left, right)
            .map_err(convert::map_pw_err)
    }

    /// Returns the current authoritative [`Revision`].
    pub const fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns `true` when backed by a live PipeWire daemon.
    pub fn is_live(&self) -> bool {
        self.backend.is_live()
    }

    /// Returns the name of the currently active profile, if any.
    pub fn active_profile(&self) -> Option<&str> {
        self.state.active_profile.as_deref()
    }

    /// Applies stored auto-routing rules to all active PipeWire application streams.
    ///
    /// Returns the number of streams/links updated.
    ///
    /// # Errors
    /// Returns [`RpcError`] if reading the PipeWire graph or updating stream metadata fails.
    pub fn reconcile_streams(&mut self) -> Result<usize, RpcError> {
        let (updated, _events) = self.reconcile_streams_with_events()?;
        Ok(updated)
    }

    /// Reconciles expired profile leases, DSP, sends, patchbay rules, and auto-routing rules,
    /// returning `(updated_count, events)` so the daemon can broadcast lease-expiry notifications.
    ///
    /// # Errors
    /// Returns [`RpcError`] if reading the PipeWire graph or updating stream metadata fails.
    pub fn reconcile_streams_with_events(
        &mut self,
    ) -> Result<(usize, Vec<EventNotification>), RpcError> {
        // Expire stale profile leases first so any reverted profile is reconciled below.
        let mut events = self
            .reconcile_profile_leases(ClientSource::Internal)
            .unwrap_or_default();
        // Devices come and go (hotplug, profile switches) and PipeWire's clock rate can change;
        // keep virtual DSP, device FX, and send links in sync.
        let snap = self.backend.snapshot().ok();
        events.extend(self.sync_dsp_passes_with_snapshot(snap.as_ref()));
        self.flush_autosave_if_due();
        let patchbay_changes = self.apply_patchbay_rules().unwrap_or(0);
        let stream_changes = self.apply_routing_rules()?;
        Ok((stream_changes + patchbay_changes, events))
    }

    /// Marks the active profile as having unsaved mutations (when `global.auto_save` is enabled).
    pub(super) fn mark_profile_dirty(&mut self) {
        if self.global.auto_save {
            self.dirty_profile = true;
            self.last_dirty_at = Some(Instant::now());
        }
    }

    /// Updates `global.default_profile` to `name` and marks `config.toml` dirty when `auto_save`
    /// is enabled.
    pub(super) fn remember_active_profile(&mut self, name: &str) {
        if self.global.auto_save && self.global.default_profile != name {
            name.clone_into(&mut self.global.default_profile);
            self.dirty_global = true;
            self.last_dirty_at = Some(Instant::now());
        }
    }

    /// Flushes any pending auto-save writes if the debounce window has elapsed.
    pub fn flush_autosave_if_due(&mut self) {
        if !self.global.auto_save || (!self.dirty_profile && !self.dirty_global) {
            return;
        }
        if self
            .last_dirty_at
            .is_some_and(|t| t.elapsed() < AUTOSAVE_DEBOUNCE)
        {
            return;
        }
        self.flush_autosave();
    }

    /// Immediately persists any pending dirty profile and/or `config.toml` when `auto_save` is
    /// enabled. Read-only targets (e.g. NixOS store symlinks) are logged and skipped cleanly.
    pub fn flush_autosave(&mut self) {
        if !self.global.auto_save {
            self.dirty_profile = false;
            self.dirty_global = false;
            self.last_dirty_at = None;
            return;
        }
        if self.dirty_profile {
            let target_name = self
                .state
                .active_profile
                .clone()
                .unwrap_or_else(|| self.global.default_profile.clone());
            match self.export_profile_config() {
                Ok(cfg) => match self.store.save_profile(&target_name, &cfg) {
                    Ok(()) => {
                        if self.state.active_profile.is_none() {
                            self.state.active_profile = Some(target_name);
                        }
                    }
                    Err(ConfigError::ReadOnly { path, reason }) => {
                        warn!(
                            path = %path.display(),
                            reason,
                            "auto-save skipped read-only profile"
                        );
                    }
                    Err(err) => {
                        warn!(error = %err, profile = %target_name, "auto-save profile failed");
                    }
                },
                Err(err) => {
                    warn!(error = %err.message, "auto-save could not export profile state");
                }
            }
            self.dirty_profile = false;
        }
        if self.dirty_global {
            match self.store.save_global(&self.global) {
                Ok(()) => {}
                Err(ConfigError::ReadOnly { path, reason }) => {
                    warn!(
                        path = %path.display(),
                        reason,
                        "auto-save skipped read-only config.toml"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "auto-save config.toml failed");
                }
            }
            self.dirty_global = false;
        }
        self.last_dirty_at = None;
    }

    /// Destroys all Klang-managed virtual nodes cleanly in PipeWire during daemon shutdown.
    pub fn shutdown(&mut self) {
        self.flush_autosave();
        // Remove device inserts first so defaults and links return to the bare devices.
        for (name, entry) in self.device_dsp.drain() {
            self.telemetry.unregister_node(entry.device_id);
            if let Err(err) = self
                .backend
                .attach_device_processor(PwNodeId(entry.device_id.0), None)
            {
                warn!(device = %name, error = %err, "failed to remove device FX on shutdown");
            }
        }
        for (_, trim) in self.managed_send_trims.drain() {
            if let Err(err) = self.backend.destroy_virtual_node(trim.node_id) {
                warn!(node_id = trim.node_id.0, error = %err, "failed to destroy send trim node on shutdown");
            }
        }
        for (id, _) in self.passive_taps.drain() {
            self.telemetry.unregister_node(id);
            drop(self.backend.attach_passive_tap(PwNodeId(id.0), None));
        }
        for vnode in &mut self.state.virtual_nodes {
            if let Some(node_id) = vnode.node_id.take() {
                self.dsp_nodes.remove(&node_id);
                self.telemetry.unregister_node(node_id);
                if let Err(err) = self.backend.destroy_virtual_node(PwNodeId(node_id.0)) {
                    warn!(node_id = node_id.0, error = %err, "failed to destroy virtual node on shutdown");
                }
            }
        }
    }

    /// Dispatches one JSON-RPC 2.0 request attributed to `source`.
    pub fn handle_request(&mut self, source: ClientSource, req: &RpcRequest) -> DispatchOutcome {
        if let Err(err) = req.validate() {
            return DispatchOutcome {
                response: RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
                ),
                events: Vec::new(),
            };
        }

        let prev_revision = self.revision;
        let params = req.params.clone().unwrap_or(Value::Null);
        let mut outcome = match self.dispatch_method(source, req.method.as_str(), params) {
            Ok((value, events)) => DispatchOutcome {
                response: RpcResponse::ok_value(req.id.clone(), value),
                events,
            },
            Err(err) => DispatchOutcome {
                response: RpcResponse::err(Some(req.id.clone()), err),
                events: Vec::new(),
            },
        };
        if self.revision != prev_revision {
            outcome.events.extend(self.sync_all_virtual_dsp());
        }
        outcome
    }

    pub(super) fn record_stream_touch(
        &mut self,
        stream_id: NodeId,
        node_name: &str,
        before_target: Option<String>,
        after_target: Option<String>,
    ) {
        self.tx_log
            .before_streams
            .entry(stream_id)
            .or_insert_with(|| StreamTargetRecord {
                node_name: node_name.to_owned(),
                target: before_target,
            });
        self.tx_log.after_streams.insert(
            stream_id,
            StreamTargetRecord {
                node_name: node_name.to_owned(),
                target: after_target,
            },
        );
    }

    pub(super) fn record_hw_touch(
        &mut self,
        node_id: NodeId,
        before_vol: (Decibels, bool),
        after_vol: (Decibels, bool),
    ) {
        self.tx_log.before_hw.entry(node_id).or_insert(before_vol);
        self.tx_log.after_hw.insert(node_id, after_vol);
    }

    pub(super) fn gain_ceiling(&self) -> f32 {
        self.global.max_gain_db.min(Decibels::HARD_MAX_GAIN.get())
    }

    pub(super) fn check_gain_ceiling(&self, gain: Decibels) -> Result<(), RpcError> {
        let ceiling = self.gain_ceiling();
        if gain.get() > ceiling {
            return Err(RpcError::new(
                RpcErrorCode::SAFETY_LIMIT,
                format!("gain {gain} exceeds safety ceiling +{ceiling:.1} dB"),
            ));
        }
        Ok(())
    }

    /// Clamps a decibel value to the configured safety ceiling.
    pub(super) fn clamp_gain_to_ceiling(&self, gain: Decibels) -> Decibels {
        let ceiling = self.gain_ceiling();
        if gain.get() > ceiling {
            Decibels::new(ceiling).unwrap_or(Decibels::ZERO)
        } else {
            gain
        }
    }

    /// Enforces the gain ceiling on a `ParametricEq` slot's preamp.
    pub(super) fn check_dsp_effect_gain_ceiling(
        &self,
        effect: &DspEffectParams,
    ) -> Result<(), RpcError> {
        if let DspEffectParams::ParametricEq { preamp_db, .. } = effect {
            self.check_gain_ceiling(*preamp_db)?;
        }
        Ok(())
    }

    /// Clamps a `ParametricEq` slot's preamp to the configured safety ceiling; returns `true`
    /// when the value changed.
    pub(super) fn clamp_dsp_effect_gain_ceiling(&self, effect: &mut DspEffectParams) -> bool {
        let DspEffectParams::ParametricEq { preamp_db, .. } = effect else {
            return false;
        };
        let clamped = self.clamp_gain_to_ceiling(*preamp_db);
        if clamped == *preamp_db {
            return false;
        }
        *preamp_db = clamped;
        true
    }

    /// Applies [`GainCeilingPolicy`] to a `ParametricEq` slot's preamp; returns `true` when
    /// clamping changed the value.
    pub(super) fn enforce_dsp_effect_gain_policy(
        &self,
        effect: &mut DspEffectParams,
        policy: GainCeilingPolicy,
    ) -> Result<bool, RpcError> {
        match policy {
            GainCeilingPolicy::Reject => {
                self.check_dsp_effect_gain_ceiling(effect)?;
                Ok(false)
            }
            GainCeilingPolicy::Clamp => Ok(self.clamp_dsp_effect_gain_ceiling(effect)),
        }
    }

    pub(super) fn find_virtual(&self, id: &str) -> Result<&VirtualNodeInfo, RpcError> {
        self.state
            .virtual_nodes
            .iter()
            .find(|n| n.id == id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("virtual node {id:?} not found"),
                )
            })
    }

    pub(super) fn find_virtual_mut(&mut self, id: &str) -> Result<&mut VirtualNodeInfo, RpcError> {
        self.state
            .virtual_nodes
            .iter_mut()
            .find(|n| n.id == id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("virtual node {id:?} not found"),
                )
            })
    }

    /// Resolves a DSP target to the `node.name` of a hardware sink or source: an existing
    /// device chain key, a logical `[devices.<alias>]` binding, or a live device by `node.name`
    /// or numeric node ID.
    fn resolve_dsp_device(&self, target: &str) -> Result<String, RpcError> {
        if self.state.device_chains.contains_key(target) {
            return Ok(target.to_owned());
        }
        let snap = self.backend.snapshot().map_err(convert::map_pw_err)?;
        if let Some(resolved) = self.resolve_device_alias(target, &snap) {
            return Ok(resolved.node_name);
        }
        let node = target
            .parse::<u32>()
            .ok()
            .and_then(|raw| snap.node(PwNodeId(raw)))
            .or_else(|| snap.node_by_name(target));
        match node {
            Some(n)
                if matches!(
                    n.media_class,
                    MediaClass::AudioSink | MediaClass::AudioSource
                ) =>
            {
                Ok(n.name.clone())
            }
            Some(_) | None => Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("virtual node or hardware device {target:?} not found"),
            )),
        }
    }

    /// Index of the virtual node a DSP target names, by logical ID or numeric node ID.
    fn dsp_virtual_index(&self, target: &str) -> Option<usize> {
        let by_id = self.state.virtual_nodes.iter().position(|n| n.id == target);
        by_id.or_else(|| {
            let raw = target.parse::<u32>().ok()?;
            self.state
                .virtual_nodes
                .iter()
                .position(|n| n.node_id == Some(NodeId(raw)))
        })
    }

    /// The effective DSP chain a `dsp.*` target names: a virtual node's, or a hardware device's
    /// (profile `[[device_fx]]` taking precedence over `[devices.<alias>]`). A device without
    /// effects yields an empty chain.
    pub(super) fn dsp_chain(&self, target: &str) -> Result<Vec<DspSlot>, RpcError> {
        if let Some(idx) = self.dsp_virtual_index(target)
            && let Some(node) = self.state.virtual_nodes.get(idx)
        {
            return Ok(node.dsp_chain.clone());
        }
        let name = self.resolve_dsp_device(target)?;
        if let Some(chain) = self.state.device_chains.get(&name) {
            return Ok(chain.clone());
        }
        let snap = self.backend.snapshot().map_err(convert::map_pw_err)?;
        Ok(self
            .effective_device_chains(&snap)
            .remove(&name)
            .unwrap_or_default())
    }

    /// Mutable form of [`Self::dsp_chain`]; seeds from `[devices.<alias>]` on first mutation
    /// (copy-on-write) or creates an empty device chain on first use.
    pub(super) fn dsp_chain_mut(&mut self, target: &str) -> Result<&mut Vec<DspSlot>, RpcError> {
        if let Some(idx) = self.dsp_virtual_index(target) {
            return self
                .state
                .virtual_nodes
                .get_mut(idx)
                .map(|node| &mut node.dsp_chain)
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NOT_FOUND,
                        format!("virtual node {target:?} not found"),
                    )
                });
        }
        let name = self.resolve_dsp_device(target)?;
        if !self.state.device_chains.contains_key(&name) {
            let snap = self.backend.snapshot().map_err(convert::map_pw_err)?;
            let seeded = self
                .effective_device_chains(&snap)
                .remove(&name)
                .unwrap_or_default();
            self.state.device_chains.insert(name.clone(), seeded);
        }
        Ok(self.state.device_chains.entry(name).or_default())
    }

    /// Drops device chains left empty by a transaction, unless the device has a non-empty
    /// fallback chain in `devices.toml` (where the empty entry acts as an explicit override,
    /// preserved even while the hardware device is unplugged).
    pub(super) fn prune_device_chains(&mut self) {
        if self.state.device_chains.is_empty() {
            return;
        }
        let fallback_devices = self
            .backend
            .snapshot()
            .map_or_default(|snap| self.devices_toml_chain_names(&snap));
        let configured_bindings: Vec<&klang_config::DeviceBindingConfig> = self
            .devices
            .devices
            .values()
            .filter(|b| !b.dsp_chain.is_empty())
            .collect();
        self.state.device_chains.retain(|name, chain| {
            !chain.is_empty()
                || fallback_devices.contains(name)
                || configured_bindings.iter().any(|binding| {
                    binding
                        .node_name
                        .as_deref()
                        .is_none_or(|pat| klang_pw::glob_matches_ignore_case(pat, name))
                })
        });
    }

    pub(super) fn bump_revision(&mut self) -> Revision {
        self.revision = self.revision.next();
        self.revision
    }

    pub(super) fn alloc_rule_id(&mut self) -> String {
        loop {
            let id = format!("rule-{}", self.next_rule_seq);
            self.next_rule_seq += 1;
            if !self.state.rules.iter().any(|r| r.id == id)
                && !self.state.patchbay_rules.iter().any(|r| r.id == id)
            {
                return id;
            }
        }
    }

    pub(super) fn alloc_slot_id(&mut self) -> String {
        loop {
            let id = format!("slot-{}", self.next_slot_seq);
            self.next_slot_seq += 1;
            let in_virtual = self
                .state
                .virtual_nodes
                .iter()
                .any(|n| n.dsp_chain.iter().any(|s| s.slot_id == id));
            let in_device = self
                .state
                .device_chains
                .values()
                .any(|chain| chain.iter().any(|s| s.slot_id == id));
            if !in_virtual && !in_device {
                return id;
            }
        }
    }
}
