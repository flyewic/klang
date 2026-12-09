//! `klangd` MIDI subsystem: ALSA sequencer port management, `midi.toml` persistence,
//! interactive MIDI Learn, and RPC dispatch for the `midi.*` namespace.

pub(crate) mod router;
mod transport;

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use klang_config::{ConfigStore, MAX_MIDI_IDLE_DEADBAND};
use klang_protocol::{
    AddMidiBindingParams, ClientSource, Decibels, EventNotification, EventTopic, ListNodesParams,
    LoadMidiPresetParams, MidiBinding, MidiBindingIdParams, MidiInputSummary, MidiPortInfo,
    MidiState, NodeInfo, Pan, ProfileNameParams, RequestId, Revision, RpcError, RpcErrorCode,
    RpcOutcome, RpcRequest, RpcResponse, SetBypassParams, SetGainParams, SetMidiConfigParams,
    SetMidiPortParams, SetPanParams, StartMidiLearnParams, ToggleTargetParams, UndoRedoParams,
    VirtualNodeInfo, methods::method,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use crate::engine_actor::EngineHandle;
use crate::midi::router::{
    MidiDispatch, MidiMessage, MidiRouter, available_presets, build_preset, validate_action,
    validate_binding,
};
use crate::midi::transport::{
    MidiTransportCommand, MidiTransportEvent, MidiTransportHandle, RawMidiPort,
    spawn_alsa_transport,
};

const MIDI_ACTOR_CAPACITY: usize = 64;
const IDLE_DEADBAND_TIMEOUT: Duration = Duration::from_millis(500);
const INPUT_NOTIFY_INTERVAL: Duration = Duration::from_millis(40);
const MAX_TRACKED_SELF_REVISIONS: usize = 64;

enum HostMsg {
    Rpc {
        req: RpcRequest,
        reply: oneshot::Sender<RpcResponse>,
    },
    #[cfg(test)]
    InjectMessage {
        port_id: String,
        port_name: String,
        message: MidiMessage,
        reply: oneshot::Sender<()>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Whether [`MidiHost`] should attach to the live ALSA MIDI sequencer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidiBackendMode {
    /// Open the ALSA MIDI sequencer when available on the host.
    LiveAlsa,
    /// Run without hardware MIDI I/O (used in `--mock` mode and unit tests).
    Offline,
}

/// Cloneable async handle to the `klangd` MIDI subsystem actor.
#[derive(Debug, Clone)]
pub(crate) struct MidiHost {
    tx: mpsc::Sender<HostMsg>,
}

impl MidiHost {
    /// Spawns the `klangd` MIDI actor, loading `midi.toml` from `store` and attaching the ALSA
    /// sequencer transport if requested and available.
    pub(crate) fn spawn(
        store: ConfigStore,
        engine: EngineHandle,
        events_tx: broadcast::Sender<EventNotification>,
        mode: MidiBackendMode,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<HostMsg>(MIDI_ACTOR_CAPACITY);
        let (config, config_load_error) = match store.load_midi() {
            Ok(cfg) => (cfg, None),
            Err(err) => {
                warn!(error = %err, "failed to load midi.toml; refusing to overwrite until fixed");
                (klang_config::MidiConfig::default(), Some(err.to_string()))
            }
        };

        let (transport_event_tx, transport_event_rx) =
            mpsc::unbounded_channel::<MidiTransportEvent>();
        let (transport, available, initial_ports) = if mode == MidiBackendMode::LiveAlsa {
            match spawn_alsa_transport(config.enabled_ports.clone(), transport_event_tx) {
                Ok((handle, ports)) => (Some(handle), true, ports),
                Err(reason) => {
                    info!(reason = %reason, "ALSA MIDI unavailable; MIDI subsystem running in offline mode");
                    (None, false, Vec::new())
                }
            }
        } else {
            (None, false, Vec::new())
        };

        let actor = MidiActor {
            store,
            config_load_error,
            engine,
            events_tx,
            router: MidiRouter::from_config(&config),
            enabled_ports: config.enabled_ports,
            ports: initial_ports,
            available,
            last_input: None,
            last_input_at: None,
            last_input_notify_at: None,
            pending_input_notify: false,
            self_revisions: VecDeque::new(),
            transport,
        };
        tokio::spawn(actor.run(rx, transport_event_rx));
        Self { tx }
    }

    /// Returns `true` if `method_name` belongs to the `midi.*` RPC namespace.
    pub(crate) fn handles_method(method_name: &str) -> bool {
        matches!(
            method_name,
            method::MIDI_STATE
                | method::MIDI_SET_PORT_ENABLED
                | method::MIDI_ADD_BINDING
                | method::MIDI_UPDATE_BINDING
                | method::MIDI_REMOVE_BINDING
                | method::MIDI_LEARN_START
                | method::MIDI_LEARN_CANCEL
                | method::MIDI_SET_CONFIG
                | method::MIDI_LOAD_PRESET
        )
    }

    /// Dispatches one `midi.*` JSON-RPC request.
    pub(crate) async fn handle_request(&self, req: &RpcRequest) -> RpcResponse {
        let id = req.id.clone();
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(HostMsg::Rpc {
                req: req.clone(),
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return RpcResponse::err(
                Some(id),
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, "MIDI host task stopped"),
            );
        }
        reply_rx.await.unwrap_or_else(|_| {
            RpcResponse::err(
                Some(id),
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, "MIDI host dropped reply"),
            )
        })
    }

    /// Cleanly stops the MIDI actor and ALSA transport thread.
    pub(crate) async fn shutdown(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(HostMsg::Shutdown { reply: reply_tx })
            .await
            .is_ok()
        {
            drop(reply_rx.await);
        }
    }

    /// Injects a synthetic MIDI message in unit/integration tests.
    #[cfg(test)]
    pub(crate) async fn inject_message(
        &self,
        port_id: &str,
        port_name: &str,
        message: MidiMessage,
    ) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(HostMsg::InjectMessage {
                port_id: port_id.to_owned(),
                port_name: port_name.to_owned(),
                message,
                reply: reply_tx,
            })
            .await
            .is_ok()
        {
            drop(reply_rx.await);
        }
    }
}

struct MidiActor {
    store: ConfigStore,
    config_load_error: Option<String>,
    engine: EngineHandle,
    events_tx: broadcast::Sender<EventNotification>,
    router: MidiRouter,
    enabled_ports: Vec<String>,
    ports: Vec<RawMidiPort>,
    available: bool,
    last_input: Option<MidiInputSummary>,
    last_input_at: Option<Instant>,
    last_input_notify_at: Option<Instant>,
    pending_input_notify: bool,
    self_revisions: VecDeque<Revision>,
    transport: Option<MidiTransportHandle>,
}

impl MidiActor {
    async fn run(
        mut self,
        mut cmd_rx: mpsc::Receiver<HostMsg>,
        mut transport_rx: mpsc::UnboundedReceiver<MidiTransportEvent>,
    ) {
        self.refresh_software_state().await;
        let mut events_rx = self.events_tx.subscribe();
        let mut housekeep = tokio::time::interval(INPUT_NOTIFY_INTERVAL);
        housekeep.set_missed_tick_behavior(MissedTickBehavior::Delay);
        housekeep.tick().await;

        loop {
            tokio::select! {
                maybe_msg = cmd_rx.recv() => {
                    let Some(msg) = maybe_msg else {
                        break;
                    };
                    match msg {
                        HostMsg::Rpc { req, reply } => {
                            let resp = self.handle_rpc(&req).await;
                            drop(reply.send(resp));
                        }
                        #[cfg(test)]
                        HostMsg::InjectMessage { port_id, port_name, message, reply } => {
                            self.handle_midi_input(&port_id, &port_name, message).await;
                            if reply.send(()).is_err() {
                                // Caller stopped waiting.
                            }
                        }
                        HostMsg::Shutdown { reply } => {
                            self.stop_transport();
                            if reply.send(()).is_err() {
                                // Caller stopped waiting.
                            }
                            return;
                        }
                    }
                }
                Some(ev) = transport_rx.recv() => {
                    match ev {
                        MidiTransportEvent::PortsChanged(ports) => {
                            self.ports = ports;
                            self.emit_midi_event("ports_changed");
                        }
                        MidiTransportEvent::Message { port_id, port_name, message } => {
                            self.handle_midi_input(&port_id, &port_name, message).await;
                        }
                    }
                }
                ev = events_rx.recv() => {
                    match ev {
                        Ok(notif)
                            if matches!(
                                notif.topic,
                                EventTopic::Mixer
                                    | EventTopic::Profile
                                    | EventTopic::Virtual
                                    | EventTopic::Graph
                            ) =>
                        {
                            if !self.consume_self_revision(notif.revision) {
                                self.refresh_software_state().await;
                            }
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            self.self_revisions.clear();
                            self.refresh_software_state().await;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = housekeep.tick() => {
                    self.tick_housekeeping();
                }
            }
        }
        self.stop_transport();
    }

    fn tick_housekeeping(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_input_at
            && now.duration_since(last) >= IDLE_DEADBAND_TIMEOUT
        {
            self.router.mark_all_idle();
            self.last_input_at = None;
        }
        if self.pending_input_notify
            && self
                .last_input_notify_at
                .is_none_or(|t| now.duration_since(t) >= INPUT_NOTIFY_INTERVAL)
        {
            self.pending_input_notify = false;
            self.last_input_notify_at = Some(now);
            self.emit_midi_event("input");
        }
    }

    fn record_self_revision(&mut self, rev: Revision) {
        if rev.0 == 0 {
            return;
        }
        if self.self_revisions.len() >= MAX_TRACKED_SELF_REVISIONS {
            self.self_revisions.pop_front();
        }
        self.self_revisions.push_back(rev);
    }

    fn consume_self_revision(&mut self, rev: Revision) -> bool {
        if let Some(pos) = self.self_revisions.iter().position(|&r| r == rev) {
            self.self_revisions.remove(pos);
            true
        } else {
            false
        }
    }

    fn stop_transport(&mut self) {
        if let Some(mut handle) = self.transport.take() {
            drop(handle.cmd_tx.send(MidiTransportCommand::Shutdown));
            if let Some(join) = handle.join.take() {
                drop(join.join());
            }
        }
    }

    fn snapshot_state(&self) -> MidiState {
        MidiState {
            available: self.available,
            idle_deadband: self.router.idle_deadband(),
            ports: self
                .ports
                .iter()
                .map(|p| MidiPortInfo {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    enabled: self.enabled_ports.iter().any(|e| e == &p.name),
                })
                .collect(),
            bindings: self.router.bindings().to_vec(),
            learning: self.router.learning_state(),
            last_input: self.last_input.clone(),
            presets: available_presets(),
        }
    }

    fn save_config(&self) -> Result<(), RpcError> {
        if let Some(reason) = &self.config_load_error {
            return Err(RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!(
                    "refusing to overwrite invalid midi.toml ({reason}); fix or remove the file first"
                ),
            ));
        }
        let cfg = self.router.to_config(&self.enabled_ports);
        self.store.save_midi(&cfg).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("failed to save midi.toml: {err}"),
            )
        })
    }

    fn emit_midi_event(&self, action: &str) {
        drop(self.events_tx.send(EventNotification {
            revision: Revision(0),
            topic: EventTopic::Midi,
            source: ClientSource::Control,
            payload: serde_json::json!({ "action": action }),
        }));
    }

    async fn handle_midi_input(&mut self, port_id: &str, port_name: &str, message: MidiMessage) {
        let result = self.router.handle_message(port_id, port_name, message);
        if result.suppressed_jitter {
            return;
        }
        let now = Instant::now();
        self.last_input = Some(result.summary);
        self.last_input_at = Some(now);

        if result.learned {
            if let Err(err) = self.save_config() {
                warn!(error = %err.message, "failed to persist learned MIDI binding");
            }
            self.pending_input_notify = false;
            self.last_input_notify_at = Some(now);
            self.emit_midi_event("learned");
            return;
        }

        let mut needs_refresh = false;
        for dispatch in result.dispatches {
            needs_refresh |= self.execute_dispatch(dispatch).await;
        }
        if needs_refresh {
            self.refresh_software_state().await;
        }

        if self
            .last_input_notify_at
            .is_none_or(|t| now.duration_since(t) >= INPUT_NOTIFY_INTERVAL)
        {
            self.pending_input_notify = false;
            self.last_input_notify_at = Some(now);
            self.emit_midi_event("input");
        } else {
            self.pending_input_notify = true;
        }
    }

    /// Dispatches one action to `klang-engine`. Returns `true` if software gain/pan state should
    /// be re-synced from the engine (e.g. after Undo, Redo, or LoadProfile).
    async fn execute_dispatch(&mut self, dispatch: MidiDispatch) -> bool {
        let mut confirm_gain: Option<(String, f32)> = None;
        let mut confirm_pan: Option<(String, f32)> = None;
        let mut is_continuous_self = false;
        let mut needs_refresh_on_ok = false;

        let req = match dispatch {
            MidiDispatch::SetGain { target, gain_db } => {
                let Ok(db) = Decibels::new(gain_db) else {
                    return false;
                };
                confirm_gain = Some((target.clone(), gain_db));
                is_continuous_self = true;
                make_internal_req(
                    method::MIXER_SET_GAIN,
                    &SetGainParams {
                        target,
                        gain_db: db,
                    },
                )
            }
            MidiDispatch::SetPan { target, pan } => {
                let Ok(p) = Pan::new(pan) else {
                    return false;
                };
                confirm_pan = Some((target.clone(), pan));
                is_continuous_self = true;
                make_internal_req(method::MIXER_SET_PAN, &SetPanParams { target, pan: p })
            }
            MidiDispatch::SetMute { target, action } => make_internal_req(
                method::MIXER_SET_MUTE,
                &ToggleTargetParams { target, action },
            ),
            MidiDispatch::SetSolo { target, action } => make_internal_req(
                method::MIXER_SET_SOLO,
                &ToggleTargetParams { target, action },
            ),
            MidiDispatch::SetMono { target, action } => make_internal_req(
                method::MIXER_SET_MONO,
                &ToggleTargetParams { target, action },
            ),
            MidiDispatch::SetDspBypass {
                target,
                slot_id,
                action,
            } => make_internal_req(
                method::DSP_SET_BYPASS,
                &SetBypassParams {
                    target,
                    slot_id,
                    action,
                },
            ),
            MidiDispatch::LoadProfile { name } => {
                needs_refresh_on_ok = true;
                make_internal_req(method::PROFILE_LOAD, &ProfileNameParams { name })
            }
            MidiDispatch::Undo => {
                needs_refresh_on_ok = true;
                make_internal_req(method::HISTORY_UNDO, &UndoRedoParams { count: 1 })
            }
            MidiDispatch::Redo => {
                needs_refresh_on_ok = true;
                make_internal_req(method::HISTORY_REDO, &UndoRedoParams { count: 1 })
            }
        };

        let Some(req) = req else {
            return false;
        };
        let outcome = self.engine.handle_request(ClientSource::Control, req).await;
        let succeeded = matches!(outcome.response.outcome, RpcOutcome::Result(_));
        if succeeded {
            if let Some((target, gain_db)) = confirm_gain {
                self.router.confirm_gain(&target, gain_db);
            }
            if let Some((target, pan)) = confirm_pan {
                self.router.confirm_pan(&target, pan);
            }
            if is_continuous_self {
                for event in &outcome.events {
                    self.record_self_revision(event.revision);
                }
            }
        } else if let RpcOutcome::Error(err) = &outcome.response.outcome {
            debug!(code = ?err.code, message = %err.message, "MIDI action rejected by engine");
        }
        for event in outcome.events {
            drop(self.events_tx.send(event));
        }
        succeeded && needs_refresh_on_ok
    }

    async fn refresh_software_state(&mut self) {
        let mut gains = HashMap::new();
        let mut pans = HashMap::new();
        if let Some(virtuals) = self.fetch_virtual_nodes().await {
            for v in virtuals {
                gains.insert(v.id.clone(), v.gain_db.get());
                pans.insert(v.id, v.pan.get());
            }
        }
        if let Some(nodes) = self.fetch_graph_nodes().await {
            for n in nodes {
                if !n.klang_managed {
                    let db = n.gain_db.get();
                    gains.insert(n.name, db);
                    gains.insert(n.id.0.to_string(), db);
                }
            }
        }
        self.router.sync_software_state(gains, pans);
    }

    async fn fetch_virtual_nodes(&self) -> Option<Vec<VirtualNodeInfo>> {
        let req = RpcRequest::without_params(RequestId::Number(0), method::VIRTUAL_LIST);
        let outcome = self
            .engine
            .handle_request(ClientSource::Internal, req)
            .await;
        match outcome.response.outcome {
            RpcOutcome::Result(val) => serde_json::from_value(val).ok(),
            RpcOutcome::Error(_) => None,
        }
    }

    async fn fetch_graph_nodes(&self) -> Option<Vec<NodeInfo>> {
        let req = make_internal_req(method::GRAPH_LIST_NODES, &ListNodesParams::default())?;
        let outcome = self
            .engine
            .handle_request(ClientSource::Internal, req)
            .await;
        match outcome.response.outcome {
            RpcOutcome::Result(val) => serde_json::from_value(val).ok(),
            RpcOutcome::Error(_) => None,
        }
    }

    #[expect(clippy::too_many_lines, reason = "flat RPC method dispatch table")]
    async fn handle_rpc(&mut self, req: &RpcRequest) -> RpcResponse {
        match req.method.as_str() {
            method::MIDI_STATE => ok_json(req.id.clone(), &self.snapshot_state()),
            method::MIDI_SET_PORT_ENABLED => {
                let params: SetMidiPortParams = match parse_params(req) {
                    Ok(p) => p,
                    Err(resp) => return resp,
                };
                let port_name = self
                    .ports
                    .iter()
                    .find(|p| p.id == params.port_id || p.name == params.port_id)
                    .map_or_else(|| params.port_id.clone(), |p| p.name.clone());

                let prev_ports = self.enabled_ports.clone();
                if params.enabled {
                    if !self.enabled_ports.iter().any(|n| n == &port_name) {
                        self.enabled_ports.push(port_name);
                    }
                } else {
                    self.enabled_ports.retain(|n| n != &port_name);
                }

                if let Err(err) = self.save_config() {
                    self.enabled_ports = prev_ports;
                    return RpcResponse::err(Some(req.id.clone()), err);
                }
                if let Some(handle) = &self.transport {
                    drop(handle.cmd_tx.send(MidiTransportCommand::SyncEnabledPorts(
                        self.enabled_ports.clone(),
                    )));
                }
                self.emit_midi_event("port_toggled");
                ok_json(req.id.clone(), &self.snapshot_state())
            }
            method::MIDI_ADD_BINDING => {
                let params: AddMidiBindingParams = match parse_params(req) {
                    Ok(p) => p,
                    Err(resp) => return resp,
                };
                let id = self.router.next_binding_id();
                let binding = MidiBinding {
                    id,
                    label: params.label,
                    enabled: params.enabled,
                    device: params.device,
                    matcher: params.matcher,
                    action: params.action,
                };
                if let Err(msg) = validate_binding(&binding) {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(RpcErrorCode::INVALID_PARAMS, msg),
                    );
                }
                let added = self.router.add_binding(binding);
                if let Err(err) = self.save_config() {
                    self.router.remove_binding(&added.id);
                    return RpcResponse::err(Some(req.id.clone()), err);
                }
                self.emit_midi_event("binding_added");
                ok_json(req.id.clone(), &added)
            }
            method::MIDI_UPDATE_BINDING => {
                let updated: MidiBinding = match parse_params(req) {
                    Ok(b) => b,
                    Err(resp) => return resp,
                };
                if let Err(msg) = validate_binding(&updated) {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(RpcErrorCode::INVALID_PARAMS, msg),
                    );
                }
                let Some(prev) = self
                    .router
                    .bindings()
                    .iter()
                    .find(|b| b.id == updated.id)
                    .cloned()
                else {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(
                            RpcErrorCode::NOT_FOUND,
                            format!("MIDI binding {:?} not found", updated.id),
                        ),
                    );
                };
                let Some(saved) = self.router.update_binding(updated) else {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(RpcErrorCode::NOT_FOUND, "MIDI binding not found"),
                    );
                };
                if let Err(err) = self.save_config() {
                    self.router.update_binding(prev);
                    return RpcResponse::err(Some(req.id.clone()), err);
                }
                self.emit_midi_event("binding_updated");
                ok_json(req.id.clone(), &saved)
            }
            method::MIDI_REMOVE_BINDING => {
                let params: MidiBindingIdParams = match parse_params(req) {
                    Ok(p) => p,
                    Err(resp) => return resp,
                };
                let Some(prev) = self
                    .router
                    .bindings()
                    .iter()
                    .find(|b| b.id == params.id)
                    .cloned()
                else {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(
                            RpcErrorCode::NOT_FOUND,
                            format!("MIDI binding {:?} not found", params.id),
                        ),
                    );
                };
                self.router.remove_binding(&params.id);
                if let Err(err) = self.save_config() {
                    self.router.add_binding(prev);
                    return RpcResponse::err(Some(req.id.clone()), err);
                }
                self.emit_midi_event("binding_removed");
                RpcResponse::ok_null(req.id.clone())
            }
            method::MIDI_LEARN_START => {
                let params: StartMidiLearnParams = match parse_params(req) {
                    Ok(p) => p,
                    Err(resp) => return resp,
                };
                if let Some(ref action) = params.action
                    && let Err(msg) = validate_action(action)
                {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(RpcErrorCode::INVALID_PARAMS, msg),
                    );
                }
                if let Err(msg) = self.router.start_learn(params.binding_id, params.action) {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(RpcErrorCode::INVALID_PARAMS, msg),
                    );
                }
                self.emit_midi_event("learn_started");
                ok_json(req.id.clone(), &self.snapshot_state())
            }
            method::MIDI_LEARN_CANCEL => {
                self.router.cancel_learn();
                self.emit_midi_event("learn_cancelled");
                ok_json(req.id.clone(), &self.snapshot_state())
            }
            method::MIDI_SET_CONFIG => {
                let params: SetMidiConfigParams = match parse_params(req) {
                    Ok(p) => p,
                    Err(resp) => return resp,
                };
                let prev_deadband = self.router.idle_deadband();
                if let Some(deadband) = params.idle_deadband {
                    if deadband > MAX_MIDI_IDLE_DEADBAND {
                        return RpcResponse::err(
                            Some(req.id.clone()),
                            RpcError::new(
                                RpcErrorCode::INVALID_PARAMS,
                                format!(
                                    "idle_deadband must be in 0..={MAX_MIDI_IDLE_DEADBAND}, got {deadband}"
                                ),
                            ),
                        );
                    }
                    self.router.set_idle_deadband(deadband);
                }
                if let Err(err) = self.save_config() {
                    self.router.set_idle_deadband(prev_deadband);
                    return RpcResponse::err(Some(req.id.clone()), err);
                }
                self.emit_midi_event("config_updated");
                ok_json(req.id.clone(), &self.snapshot_state())
            }
            method::MIDI_LOAD_PRESET => {
                let params: LoadMidiPresetParams = match parse_params(req) {
                    Ok(p) => p,
                    Err(resp) => return resp,
                };
                let channels: Vec<(String, String)> = self
                    .fetch_virtual_nodes()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|v| (v.id, v.label))
                    .collect();
                let Some(bindings) = build_preset(&params.preset, &channels) else {
                    return RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(
                            RpcErrorCode::NOT_FOUND,
                            format!("unknown MIDI preset {:?}", params.preset),
                        ),
                    );
                };
                let prev_bindings = self.router.bindings().to_vec();
                self.router.replace_bindings(bindings);
                if let Err(err) = self.save_config() {
                    self.router.replace_bindings(prev_bindings);
                    return RpcResponse::err(Some(req.id.clone()), err);
                }
                self.emit_midi_event("preset_loaded");
                ok_json(req.id.clone(), &self.snapshot_state())
            }
            _ => RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(
                    RpcErrorCode::METHOD_NOT_FOUND,
                    format!("unknown MIDI method {:?}", req.method),
                ),
            ),
        }
    }
}

fn parse_params<T: DeserializeOwned>(req: &RpcRequest) -> Result<T, RpcResponse> {
    let raw = req.params.clone().unwrap_or(Value::Null);
    serde_json::from_value(raw).map_err(|err| {
        RpcResponse::err(
            Some(req.id.clone()),
            RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()),
        )
    })
}

fn ok_json<T: Serialize>(id: RequestId, value: &T) -> RpcResponse {
    match serde_json::to_value(value) {
        Ok(val) => RpcResponse {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id: Some(id),
            outcome: RpcOutcome::Result(val),
        },
        Err(err) => RpcResponse::err(
            Some(id),
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()),
        ),
    }
}

fn make_internal_req<T: Serialize>(method_name: &str, params: &T) -> Option<RpcRequest> {
    RpcRequest::new(RequestId::Number(0), method_name, params).ok()
}
