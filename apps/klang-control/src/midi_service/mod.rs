//! External MIDI service hosted by `klang-control` and registered on `klangd` via `services.register`.
//!
//! Owns the ALSA MIDI sequencer transport, `midi.toml` persistence, ADC jitter deadband,
//! soft-takeover pickup, MIDI Learn, and all `midi.*` RPC methods.

pub(crate) mod router;
pub(crate) mod transport;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use klang_client::{ClientConfig, KlangClient, ServiceLease};
use klang_config::{ConfigStore, MAX_MIDI_IDLE_DEADBAND, MidiConfig};
use klang_protocol::methods::method;
use klang_protocol::{
    AddMidiBindingParams, ClientSource, Decibels, EventNotification, EventTopic, ListNodesParams,
    LoadMidiPresetParams, MidiBinding, MidiBindingIdParams, MidiInputSummary, MidiPortInfo,
    MidiState, Pan, ProfileNameParams, RegisterServiceParams, RpcError, RpcErrorCode, RpcRequest,
    RpcResponse, SetBypassParams, SetGainParams, SetMidiConfigParams, SetMidiPortParams,
    SetPanParams, StartMidiLearnParams, ToggleTargetParams, UndoRedoParams,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::{debug, info, warn};

use self::router::{
    MidiDispatch, MidiRouter, available_presets, build_preset, validate_action, validate_binding,
};
use self::transport::{
    MidiTransportCommand, MidiTransportEvent, MidiTransportHandle, RawMidiPort,
    spawn_alsa_transport,
};

/// Idle timeout before the ADC jitter deadband re-engages on continuous controls.
const IDLE_DEADBAND_TIMEOUT: Duration = Duration::from_millis(500);
/// Minimum interval between throttled `EventTopic::Midi` live-monitor broadcasts.
const MIDI_MONITOR_THROTTLE: Duration = Duration::from_millis(40);
/// Delay before retrying connection / service registration after `klangd` disconnects.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// Controls whether the MIDI service opens a real ALSA sequencer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidiBackendMode {
    Live,
}

/// Runs the `klang-control` MIDI service until `shutdown_rx` resolves.
pub(crate) async fn run_midi_service(
    socket_path: PathBuf,
    store: ConfigStore,
    mode: MidiBackendMode,
    shutdown_rx: oneshot::Receiver<()>,
) {
    let (transport_tx, transport_rx) = mpsc::unbounded_channel();
    run_midi_service_inner(
        socket_path,
        store,
        mode,
        transport_tx,
        transport_rx,
        shutdown_rx,
    )
    .await;
}

#[expect(
    clippy::too_many_lines,
    reason = "single actor loop owning MIDI transport, RPC serving, and klangd reconnect"
)]
async fn run_midi_service_inner(
    socket_path: PathBuf,
    store: ConfigStore,
    mode: MidiBackendMode,
    transport_tx: mpsc::UnboundedSender<MidiTransportEvent>,
    mut transport_rx: mpsc::UnboundedReceiver<MidiTransportEvent>,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    let (initial_cfg, config_load_failed) = match store.load_midi() {
        Ok(cfg) => (cfg, false),
        Err(err) => {
            warn!(
                error = %err,
                "failed to load midi.toml; using defaults without overwriting file on disk"
            );
            (MidiConfig::default(), true)
        }
    };

    let enabled_ports = initial_cfg.enabled_ports.clone();
    let (transport, discovered_ports, available) = match mode {
        MidiBackendMode::Live => match spawn_alsa_transport(enabled_ports.clone(), transport_tx) {
            Ok((handle, ports)) => (Some(handle), ports, true),
            Err(reason) => {
                warn!(reason = %reason, "ALSA MIDI unavailable; MIDI service running in unavailable mode");
                (None, Vec::new(), false)
            }
        },
    };

    let mut state = MidiServiceState {
        store,
        config_load_failed,
        router: MidiRouter::from_config(&initial_cfg),
        enabled_ports,
        discovered_ports,
        transport,
        available,
        last_input: None,
    };

    loop {
        let cfg = ClientConfig::new(
            format!("klang-control/{}", env!("CARGO_PKG_VERSION")),
            ClientSource::Control,
        )
        .with_socket_path(socket_path.clone());

        let client = tokio::select! {
            _ = &mut shutdown_rx => {
                state.shutdown_transport();
                return;
            }
            res = KlangClient::connect(cfg) => match res {
                Ok(c) => c,
                Err(err) => {
                    debug!(error = %err, "waiting for klangd control socket");
                    tokio::select! {
                        _ = &mut shutdown_rx => {
                            state.shutdown_transport();
                            return;
                        }
                        () = tokio::time::sleep(RECONNECT_DELAY) => continue,
                    }
                }
            },
        };

        let reg_params = RegisterServiceParams {
            id: "klang-control".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: vec!["midi.v1".to_owned()],
            methods: vec!["*".to_owned()],
            topics: vec![EventTopic::Midi],
            ttl_secs: None,
            request_timeout_ms: None,
        };

        let mut lease = match client.register_service(&reg_params).await {
            Ok(lease) => lease,
            Err(err) => {
                warn!(error = %err, "failed to register midi service on klangd; retrying");
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        state.shutdown_transport();
                        return;
                    }
                    () = tokio::time::sleep(RECONNECT_DELAY) => continue,
                }
            }
        };

        info!(
            lease_id = lease.lease_id(),
            available = state.available,
            bindings = state.router.bindings().len(),
            "registered midi service with klangd"
        );

        let mut events = client.events();
        if let Err(err) = client
            .subscribe(vec![
                EventTopic::Mixer,
                EventTopic::Virtual,
                EventTopic::Graph,
                EventTopic::Profile,
                EventTopic::History,
            ])
            .await
        {
            warn!(error = %err, "failed to subscribe to klangd events for MIDI pickup sync");
        }

        state.sync_software_state(&client).await;

        let should_exit = run_connected_loop(
            &mut state,
            &client,
            &mut lease,
            &mut events,
            &mut transport_rx,
            &mut shutdown_rx,
        )
        .await;

        if should_exit {
            if let Err(err) = lease.unregister().await {
                debug!(error = %err, "midi service unregister on shutdown failed");
            }
            state.shutdown_transport();
            return;
        }

        warn!("lost connection to klangd; will reconnect midi service");
        tokio::select! {
            _ = &mut shutdown_rx => {
                state.shutdown_transport();
                return;
            }
            () = tokio::time::sleep(RECONNECT_DELAY) => {}
        }
    }
}

/// Runs while connected and registered with `klangd`. Returns `true` on clean shutdown,
/// or `false` if the socket closed and the caller should reconnect.
async fn run_connected_loop(
    state: &mut MidiServiceState,
    client: &KlangClient,
    lease: &mut ServiceLease,
    events: &mut broadcast::Receiver<EventNotification>,
    transport_rx: &mut mpsc::UnboundedReceiver<MidiTransportEvent>,
    shutdown_rx: &mut oneshot::Receiver<()>,
) -> bool {
    let mut idle_interval = tokio::time::interval(IDLE_DEADBAND_TIMEOUT);
    idle_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut monitor_interval = tokio::time::interval(MIDI_MONITOR_THROTTLE);
    monitor_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_continuous_at: Option<Instant> = None;
    let mut monitor_dirty = false;

    loop {
        tokio::select! {
            _ = &mut *shutdown_rx => return true,

            req = lease.next_request() => {
                let Some(req) = req else {
                    return false;
                };
                let (response, changed) = state.handle_rpc(req, client).await;
                if let Err(err) = lease.respond(&response).await {
                    warn!(error = %err, "failed to send proxied midi RPC response");
                    return false;
                }
                if changed {
                    monitor_dirty = false;
                    if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "updated" })).await {
                        debug!(error = %err, "failed to publish midi event");
                    }
                }
            }

            Some(ev) = transport_rx.recv() => {
                match ev {
                    MidiTransportEvent::PortsChanged(ports) => {
                        state.discovered_ports = ports;
                        monitor_dirty = false;
                        if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "ports_changed" })).await {
                            debug!(error = %err, "failed to publish midi ports_changed event");
                        }
                    }
                    MidiTransportEvent::Message { port_id, port_name, message } => {
                        let result = state.router.handle_message(&port_id, &port_name, message);
                        state.last_input = Some(result.summary);
                        if !result.suppressed_jitter {
                            last_continuous_at = Some(Instant::now());
                            monitor_dirty = true;
                        }
                        if result.learned {
                            if let Err(err) = state.persist_config() {
                                warn!(error = %err, "failed to persist learned MIDI binding");
                            }
                            monitor_dirty = false;
                            if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "learned" })).await {
                                debug!(error = %err, "failed to publish midi learned event");
                            }
                        }
                        for dispatch in result.dispatches {
                            state.dispatch_action(client, dispatch).await;
                        }
                    }
                }
            }

            ev = events.recv() => {
                match ev {
                    Ok(notif) => {
                        if notif.source == ClientSource::Control {
                            continue;
                        }
                        if matches!(
                            notif.topic,
                            EventTopic::Mixer
                                | EventTopic::Virtual
                                | EventTopic::Graph
                                | EventTopic::Profile
                                | EventTopic::History
                        ) {
                            state.sync_software_state(client).await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        debug!(skipped, "MIDI service lagged behind klangd events; resyncing pickup state");
                        state.sync_software_state(client).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => return false,
                }
            }

            _ = idle_interval.tick() => {
                if last_continuous_at.is_some_and(|t| t.elapsed() >= IDLE_DEADBAND_TIMEOUT) {
                    state.router.mark_all_idle();
                    last_continuous_at = None;
                }
            }

            _ = monitor_interval.tick() => {
                if monitor_dirty {
                    monitor_dirty = false;
                    if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "input" })).await {
                        debug!(error = %err, "failed to publish midi input event");
                    }
                }
            }
        }
    }
}

struct MidiServiceState {
    store: ConfigStore,
    config_load_failed: bool,
    router: MidiRouter,
    enabled_ports: Vec<String>,
    discovered_ports: Vec<RawMidiPort>,
    transport: Option<MidiTransportHandle>,
    available: bool,
    last_input: Option<MidiInputSummary>,
}

impl MidiServiceState {
    fn shutdown_transport(&mut self) {
        if let Some(mut handle) = self.transport.take() {
            drop(handle.cmd_tx.send(MidiTransportCommand::Shutdown));
            if let Some(join) = handle.join.take() {
                drop(join.join());
            }
        }
    }

    fn snapshot(&self) -> MidiState {
        let ports = self
            .discovered_ports
            .iter()
            .map(|p| {
                let enabled = self
                    .enabled_ports
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(&p.name));
                MidiPortInfo {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    enabled,
                }
            })
            .collect();

        MidiState {
            available: self.available,
            ports,
            idle_deadband: self.router.idle_deadband(),
            bindings: self.router.bindings().to_vec(),
            learning: self.router.learning_state(),
            last_input: self.last_input.clone(),
            presets: available_presets(),
        }
    }

    fn persist_config(&self) -> Result<(), String> {
        if self.config_load_failed {
            return Err(
                "midi.toml failed to load at startup; fix or remove the invalid file before saving changes"
                    .to_owned(),
            );
        }
        let cfg = self.router.to_config(&self.enabled_ports);
        self.store
            .save_midi(&cfg)
            .map_err(|err| format!("saving midi.toml: {err}"))
    }

    fn sync_transport_ports(&self) {
        if let Some(ref handle) = self.transport {
            drop(handle.cmd_tx.send(MidiTransportCommand::SyncEnabledPorts(
                self.enabled_ports.clone(),
            )));
        }
    }

    async fn sync_software_state(&mut self, client: &KlangClient) {
        let mut gains = HashMap::new();
        let mut pans = HashMap::new();

        if let Ok(virtuals) = client.list_virtual().await {
            for v in virtuals {
                gains.insert(v.id.clone(), v.gain_db.get());
                pans.insert(v.id, v.pan.get());
            }
        }
        if let Ok(nodes) = client.list_nodes(&ListNodesParams::default()).await {
            for n in nodes {
                gains.insert(n.id.0.to_string(), n.gain_db.get());
            }
        }

        self.router.sync_software_state(gains, pans);
    }

    async fn dispatch_action(&mut self, client: &KlangClient, dispatch: MidiDispatch) {
        match dispatch {
            MidiDispatch::SetGain { target, gain_db } => {
                let Ok(db) = Decibels::new(gain_db) else {
                    return;
                };
                match client
                    .set_gain(&SetGainParams {
                        target: target.clone(),
                        gain_db: db,
                    })
                    .await
                {
                    Ok(()) => self.router.confirm_gain(&target, gain_db),
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_gain failed"),
                }
            }
            MidiDispatch::SetPan { target, pan } => {
                let Ok(clamped_pan) = Pan::new(pan) else {
                    return;
                };
                match client
                    .set_pan(&SetPanParams {
                        target: target.clone(),
                        pan: clamped_pan,
                    })
                    .await
                {
                    Ok(()) => self.router.confirm_pan(&target, pan),
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_pan failed"),
                }
            }
            MidiDispatch::SetMute { target, action } => {
                if let Err(err) = client
                    .set_mute(&ToggleTargetParams {
                        target: target.clone(),
                        action,
                    })
                    .await
                {
                    debug!(target = %target, error = %err, "MIDI set_mute failed");
                }
            }
            MidiDispatch::SetSolo { target, action } => {
                if let Err(err) = client
                    .set_solo(&ToggleTargetParams {
                        target: target.clone(),
                        action,
                    })
                    .await
                {
                    debug!(target = %target, error = %err, "MIDI set_solo failed");
                }
            }
            MidiDispatch::SetMono { target, action } => {
                if let Err(err) = client
                    .set_mono(&ToggleTargetParams {
                        target: target.clone(),
                        action,
                    })
                    .await
                {
                    debug!(target = %target, error = %err, "MIDI set_mono failed");
                }
            }
            MidiDispatch::SetDspBypass {
                target,
                slot_id,
                action,
            } => {
                if let Err(err) = client
                    .set_bypass(&SetBypassParams {
                        target: target.clone(),
                        slot_id,
                        action,
                    })
                    .await
                {
                    debug!(target = %target, error = %err, "MIDI set_bypass failed");
                }
            }
            MidiDispatch::LoadProfile { name } => {
                match client
                    .load_profile(&ProfileNameParams { name: name.clone() })
                    .await
                {
                    Ok(()) => self.sync_software_state(client).await,
                    Err(err) => debug!(profile = %name, error = %err, "MIDI load_profile failed"),
                }
            }
            MidiDispatch::Undo => match client.undo(&UndoRedoParams { count: 1 }).await {
                Ok(_) => self.sync_software_state(client).await,
                Err(err) => debug!(error = %err, "MIDI undo failed"),
            },
            MidiDispatch::Redo => match client.redo(&UndoRedoParams { count: 1 }).await {
                Ok(_) => self.sync_software_state(client).await,
                Err(err) => debug!(error = %err, "MIDI redo failed"),
            },
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single dispatch table for all 9 midi.* RPC methods"
    )]
    async fn handle_rpc(&mut self, req: RpcRequest, client: &KlangClient) -> (RpcResponse, bool) {
        let id = req.id;
        match req.method.as_str() {
            method::MIDI_STATE => (ok_resp(id, &self.snapshot()), false),

            method::MIDI_SET_PORT_ENABLED => {
                let params: SetMidiPortParams = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                if params.port_id.trim().is_empty() {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(
                                RpcErrorCode::INVALID_PARAMS,
                                "port_id must not be empty",
                            ),
                        ),
                        false,
                    );
                }
                let port_name = self
                    .discovered_ports
                    .iter()
                    .find(|p| {
                        p.id == params.port_id || p.name.eq_ignore_ascii_case(&params.port_id)
                    })
                    .map_or_else(|| params.port_id.clone(), |p| p.name.clone());
                let prev = self.enabled_ports.clone();
                if params.enabled {
                    if !self
                        .enabled_ports
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&port_name))
                    {
                        self.enabled_ports.push(port_name);
                    }
                } else {
                    self.enabled_ports
                        .retain(|p| !p.eq_ignore_ascii_case(&port_name));
                }
                if let Err(err) = self.persist_config() {
                    self.enabled_ports = prev;
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                self.sync_transport_ports();
                (ok_resp(id, &self.snapshot()), true)
            }

            method::MIDI_ADD_BINDING => {
                let params: AddMidiBindingParams = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                let binding = MidiBinding {
                    id: self.router.next_binding_id(),
                    label: params.label,
                    enabled: params.enabled,
                    device: params.device,
                    matcher: params.matcher,
                    action: params.action,
                };
                if let Err(err) = validate_binding(&binding) {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INVALID_PARAMS, err),
                        ),
                        false,
                    );
                }
                let added = self.router.add_binding(binding);
                if let Err(err) = self.persist_config() {
                    let _ = self.router.remove_binding(&added.id);
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (ok_resp(id, &added), true)
            }

            method::MIDI_UPDATE_BINDING => {
                let binding: MidiBinding = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                if let Err(err) = validate_binding(&binding) {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INVALID_PARAMS, err),
                        ),
                        false,
                    );
                }
                let prev = self
                    .router
                    .bindings()
                    .iter()
                    .find(|b| b.id == binding.id)
                    .cloned();
                let Some(updated) = self.router.update_binding(binding) else {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::NOT_FOUND, "unknown MIDI binding id"),
                        ),
                        false,
                    );
                };
                if let Err(err) = self.persist_config() {
                    if let Some(old) = prev {
                        drop(self.router.update_binding(old));
                    }
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (ok_resp(id, &updated), true)
            }

            method::MIDI_REMOVE_BINDING => {
                let params: MidiBindingIdParams = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                let prev = self.router.bindings().to_vec();
                if !self.router.remove_binding(&params.id) {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(
                                RpcErrorCode::NOT_FOUND,
                                format!("unknown MIDI binding id {:?}", params.id),
                            ),
                        ),
                        false,
                    );
                }
                if let Err(err) = self.persist_config() {
                    self.router.replace_bindings(prev);
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (ok_resp(id, &json!({ "ok": true })), true)
            }

            method::MIDI_LEARN_START => {
                let params: StartMidiLearnParams = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                if let Some(ref action) = params.action
                    && let Err(err) = validate_action(action)
                {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INVALID_PARAMS, err),
                        ),
                        false,
                    );
                }
                if let Err(err) = self.router.start_learn(params.binding_id, params.action) {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INVALID_PARAMS, err),
                        ),
                        false,
                    );
                }
                (ok_resp(id, &self.snapshot()), true)
            }

            method::MIDI_LEARN_CANCEL => {
                self.router.cancel_learn();
                (ok_resp(id, &self.snapshot()), true)
            }

            method::MIDI_SET_CONFIG => {
                let params: SetMidiConfigParams = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                let prev_deadband = self.router.idle_deadband();
                if let Some(deadband) = params.idle_deadband {
                    if deadband > MAX_MIDI_IDLE_DEADBAND {
                        return (
                            RpcResponse::err(
                                Some(id),
                                RpcError::new(
                                    RpcErrorCode::INVALID_PARAMS,
                                    format!(
                                        "idle_deadband {deadband} exceeds maximum {MAX_MIDI_IDLE_DEADBAND}"
                                    ),
                                ),
                            ),
                            false,
                        );
                    }
                    self.router.set_idle_deadband(deadband);
                }
                if let Err(err) = self.persist_config() {
                    self.router.set_idle_deadband(prev_deadband);
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (ok_resp(id, &self.snapshot()), true)
            }

            method::MIDI_LOAD_PRESET => {
                let params: LoadMidiPresetParams = match parse_params(req.params) {
                    Ok(p) => p,
                    Err(err) => return (RpcResponse::err(Some(id), err), false),
                };
                let virtual_channels: Vec<(String, String)> = client
                    .list_virtual()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|v| (v.id, v.label))
                    .collect();
                let Some(bindings) = build_preset(&params.preset, &virtual_channels) else {
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(
                                RpcErrorCode::NOT_FOUND,
                                format!("unknown MIDI preset {:?}", params.preset),
                            ),
                        ),
                        false,
                    );
                };
                let prev = self.router.bindings().to_vec();
                self.router.replace_bindings(bindings);
                if let Err(err) = self.persist_config() {
                    self.router.replace_bindings(prev);
                    return (
                        RpcResponse::err(
                            Some(id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (ok_resp(id, &self.snapshot()), true)
            }

            other => (
                RpcResponse::err(
                    Some(id),
                    RpcError::new(
                        RpcErrorCode::METHOD_NOT_FOUND,
                        format!("unknown method: {other}"),
                    ),
                ),
                false,
            ),
        }
    }
}

fn parse_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcError> {
    let value = params.unwrap_or_else(|| json!({}));
    serde_json::from_value(value).map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("invalid params: {err}"),
        )
    })
}

fn ok_resp<T: Serialize>(id: klang_protocol::RequestId, value: &T) -> RpcResponse {
    match RpcResponse::ok(id.clone(), value) {
        Ok(resp) => resp,
        Err(err) => RpcResponse::err(
            Some(id),
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("encoding response: {err}"),
            ),
        ),
    }
}
