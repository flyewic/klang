//! External MIDI service hosted by `klang-control` and registered on `klangd` via `services.register`.
//!
//! Owns the ALSA MIDI sequencer transport, `midi.toml` persistence, ADC jitter deadband,
//! soft-takeover pickup, MIDI Learn, and all `midi.*` RPC methods.

pub(crate) mod capture;
mod convert;
mod feedback;
pub(crate) mod router;
mod surface;
pub(crate) mod transport;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use klang_client::{ClientConfig, KlangClient, ServiceLease};
use klang_config::{ConfigStore, MAX_MIDI_IDLE_DEADBAND, MidiConfig};
use klang_protocol::methods::method;
use klang_protocol::{
    AddMidiBindingParams, AssignMidiControlsParams, ClientSource, Decibels, DspEffectParams,
    EventNotification, EventTopic, ListNodesParams, LoadMidiPresetParams, MAX_MIDI_LAYER,
    MidiAction, MidiBinding, MidiBindingIdParams, MidiCaptureEvent, MidiCaptureState,
    MidiControlRef, MidiInputSummary, MidiMatcher, MidiPortInfo, MidiState, MidiSurface,
    MidiSurfaceFile, MidiSurfaceIdParams, Pan, ProfileNameParams, RegisterServiceParams, RpcError,
    RpcErrorCode, RpcRequest, RpcResponse, SetBypassParams, SetGainParams, SetMidiConfigParams,
    SetMidiPortParams, SetPanParams, StartMidiCaptureParams, StartMidiLearnParams,
    TargetNodeParams, ToggleTargetParams, UndoRedoParams, UpdateEffectParams, port_glob_matches,
};
use serde_json::json;
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::{debug, info, warn};

use self::capture::CaptureSession;
use self::convert::{
    surface_from_toml_with_description, surface_to_toml, surface_to_toml_with_description,
    validate_surface,
};
use self::feedback::{MixerSnapshot, feedback_messages};
use self::router::{
    MidiDispatch, MidiMessage, MidiRouter, RouterSnapshot, available_presets, build_preset,
    push_coalesced_dispatch, validate_action, validate_binding,
};
use self::transport::{
    MidiTransportCommand, MidiTransportEvent, MidiTransportHandle, PortFilter, RawMidiPort,
    spawn_alsa_transport,
};

/// Idle timeout before the ADC jitter deadband re-engages on continuous controls.
const IDLE_DEADBAND_TIMEOUT: Duration = Duration::from_millis(500);
/// How often an observing capture session is polled to close its window.
const CAPTURE_POLL: Duration = Duration::from_millis(40);
/// Minimum interval between throttled `EventTopic::Midi` live-monitor broadcasts (~60 Hz).
const MIDI_MONITOR_THROTTLE: Duration = Duration::from_millis(16);
/// Delay before retrying connection / service registration after `klangd` disconnects.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// Runs the `klang-control` MIDI service until `shutdown_rx` resolves.
pub(crate) async fn run_midi_service(
    socket_path: PathBuf,
    store: ConfigStore,
    shutdown_rx: oneshot::Receiver<()>,
) {
    run_midi_service_inner(socket_path, store, shutdown_rx).await;
}

#[expect(
    clippy::too_many_lines,
    reason = "single actor loop owning MIDI transport, RPC serving, and klangd reconnect"
)]
async fn run_midi_service_inner(
    socket_path: PathBuf,
    store: ConfigStore,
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
    let mut state = MidiServiceState {
        store,
        config_load_failed,
        router: MidiRouter::from_config(&initial_cfg),
        enabled_ports,
        discovered_ports: Vec::new(),
        transport: None,
        available: false,
        last_input: None,
        dsp_slots: HashMap::new(),
        capture: None,
        discovered: Vec::new(),
        last_capture: None,
        capture_seq: 0,
        mixer: MixerSnapshot::default(),
        sent_feedback: HashMap::new(),
        own_events: HashMap::new(),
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

        // Start the ALSA transport only after registration succeeds: a duplicate instance or
        // an unreachable daemon must not accumulate an unbounded MIDI event queue.
        let mut transport_rx = state.start_transport();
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
                EventTopic::Dsp,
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

        state.shutdown_transport();
        if should_exit {
            if let Err(err) = lease.unregister().await {
                debug!(error = %err, "midi service unregister on shutdown failed");
            }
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
#[expect(
    clippy::too_many_lines,
    reason = "the select! loop over every event source"
)]
async fn run_connected_loop(
    state: &mut MidiServiceState,
    client: &KlangClient,
    lease: &mut ServiceLease,
    events: &mut broadcast::Receiver<EventNotification>,
    transport_rx: &mut mpsc::UnboundedReceiver<MidiTransportEvent>,
    shutdown_rx: &mut oneshot::Receiver<()>,
) -> bool {
    state.own_events.clear();
    let mut idle_interval = tokio::time::interval(IDLE_DEADBAND_TIMEOUT);
    idle_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut monitor_interval = tokio::time::interval(MIDI_MONITOR_THROTTLE);
    monitor_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut capture_interval = tokio::time::interval(CAPTURE_POLL);
    capture_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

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

            maybe_ev = transport_rx.recv(), if state.transport.is_some() => {
                let Some(first_ev) = maybe_ev else {
                    state.shutdown_transport();
                    state.available = false;
                    state.discovered_ports.clear();
                    debug!("MIDI transport exited; continuing without ALSA input");
                    continue;
                };
                let mut batch = vec![first_ev];
                while let Ok(next_ev) = transport_rx.try_recv() {
                    batch.push(next_ev);
                }
                let mut dispatches = Vec::new();
                // Controls that produced a dispatch; their own feedback is not echoed back.
                let mut moved: Vec<MidiMatcher> = Vec::new();
                for ev in batch {
                    match ev {
                        MidiTransportEvent::PortsChanged(ports) => {
                            state.discovered_ports = ports;
                            state.enable_recognised_ports();
                            // A replugged controller forgets its LEDs: resend everything.
                            state.sent_feedback.clear();
                            state.refresh_feedback(&[]);
                            monitor_dirty = false;
                            if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "ports_changed" })).await {
                                debug!(error = %err, "failed to publish midi ports_changed event");
                            }
                        }
                        MidiTransportEvent::Message { port_id, port_name, message } => {
                            if state.capture.is_some() {
                                state.last_input = Some(MidiRouter::summarize(&port_id, &port_name, message));
                                monitor_dirty = true;
                                let captured = state
                                    .capture
                                    .as_mut()
                                    .and_then(|c| c.feed(Instant::now(), &port_name, message));
                                if let Some(captured) = captured
                                    && state.apply_capture(&captured)
                                {
                                    monitor_dirty = false;
                                    if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "captured" })).await {
                                        debug!(error = %err, "failed to publish midi captured event");
                                    }
                                }
                                continue;
                            }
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
                            if result.layer_changed {
                                state.refresh_feedback(&[]);
                                monitor_dirty = false;
                                if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "layer" })).await {
                                    debug!(error = %err, "failed to publish midi layer event");
                                }
                            }
                            if !result.dispatches.is_empty() && !moved.contains(&message.matcher()) {
                                moved.push(message.matcher());
                            }
                            for dispatch in result.dispatches {
                                push_coalesced_dispatch(&mut dispatches, dispatch);
                            }
                        }
                    }
                }
                let toggled = dispatches.iter().any(MidiDispatch::is_toggle);
                for dispatch in dispatches {
                    state.dispatch_action(client, dispatch).await;
                }
                if !moved.is_empty() {
                    if toggled {
                        state.refresh_toggle_state(client).await;
                    }
                    state.refresh_feedback(&moved);
                }
            }

            ev = events.recv() => {
                let Some(need_sync) = drain_resync_events(ev, events, &mut state.own_events) else {
                    return false;
                };
                if need_sync {
                    state.sync_software_state(client).await;
                }
            }

            _ = idle_interval.tick(), if last_continuous_at.is_some() => {
                if last_continuous_at.is_some_and(|t| t.elapsed() >= IDLE_DEADBAND_TIMEOUT) {
                    state.router.mark_all_idle();
                    last_continuous_at = None;
                }
            }

            _ = capture_interval.tick(), if state.capture.as_ref().is_some_and(CaptureSession::observing) => {
                let captured = state.capture.as_mut().and_then(|c| c.poll(Instant::now()));
                if let Some(captured) = captured
                    && state.apply_capture(&captured)
                {
                    monitor_dirty = false;
                    if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "captured" })).await {
                        debug!(error = %err, "failed to publish midi captured event");
                    }
                }
            }

            _ = monitor_interval.tick(), if monitor_dirty => {
                monitor_dirty = false;
                if let Err(err) = lease.publish_event(EventTopic::Midi, json!({ "action": "input" })).await {
                    debug!(error = %err, "failed to publish midi input event");
                }
            }
        }
    }
}

/// Drains `first` plus everything already queued on `events`, returning whether any of them
/// calls for a pickup resync, or `None` once the event stream closed.
fn drain_resync_events(
    first: Result<EventNotification, broadcast::error::RecvError>,
    events: &mut broadcast::Receiver<EventNotification>,
    own_events: &mut HashMap<EventTopic, u32>,
) -> Option<bool> {
    let mut need_sync = match first {
        Ok(notif) => should_resync_event(&notif, own_events),
        Err(broadcast::error::RecvError::Lagged(skipped)) => {
            debug!(
                skipped,
                "MIDI service lagged behind klangd events; resyncing pickup state"
            );
            own_events.clear();
            true
        }
        Err(broadcast::error::RecvError::Closed) => return None,
    };
    loop {
        match events.try_recv() {
            Ok(notif) => need_sync |= should_resync_event(&notif, own_events),
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                debug!(
                    skipped,
                    "MIDI service lagged behind klangd events; resyncing pickup state"
                );
                own_events.clear();
                need_sync = true;
            }
            Err(broadcast::error::TryRecvError::Empty) => return Some(need_sync),
            Err(broadcast::error::TryRecvError::Closed) => return None,
        }
    }
}

/// Whether an event warrants a pickup/feedback resync. Control-source events are resynced
/// too (for example `klang-desktop` profile-lease changes); only this service's own echoed
/// mixer/DSP dispatches are skipped so fast fader moves don't trigger a snapshot storm.
fn should_resync_for_event(notif: &EventNotification) -> bool {
    matches!(
        notif.topic,
        EventTopic::Mixer
            | EventTopic::Virtual
            | EventTopic::Dsp
            | EventTopic::Graph
            | EventTopic::Profile
            | EventTopic::History
    )
}

fn should_resync_event(
    notif: &EventNotification,
    own_events: &mut HashMap<EventTopic, u32>,
) -> bool {
    if notif.source == ClientSource::Control
        && let Some(remaining) = own_events.get_mut(&notif.topic)
        && *remaining > 0
    {
        *remaining -= 1;
        if *remaining == 0 {
            own_events.remove(&notif.topic);
        }
        return false;
    }
    should_resync_for_event(notif)
}

/// Parses `req` params into `T`, or returns an invalid-params response to the caller.
macro_rules! parse_params {
    ($req:expr, $ty:ty) => {
        match $req.parse_params::<$ty>() {
            Ok(params) => params,
            Err(err) => return (RpcResponse::err(Some($req.id.clone()), err), false),
        }
    };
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
    dsp_slots: HashMap<(String, String), DspEffectParams>,
    /// Active walk-the-board or discover session.
    capture: Option<CaptureSession>,
    /// Control IDs added by the current discover session (re-laid out on every addition).
    discovered: Vec<String>,
    last_capture: Option<MidiCaptureEvent>,
    capture_seq: u64,
    /// Mixer state mirrored to surface feedback outputs.
    mixer: MixerSnapshot,
    /// Last feedback value sent per `(port, matcher)`, so only changes go out.
    sent_feedback: HashMap<(String, MidiMatcher), u8>,
    /// Events expected from this service's own successful mixer/DSP RPCs, by topic.
    own_events: HashMap<EventTopic, u32>,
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

    /// Opens the ALSA MIDI transport for a newly registered service session. Called only after
    /// `services.register` succeeds so duplicates or a disconnected daemon never queue events.
    fn start_transport(&mut self) -> mpsc::UnboundedReceiver<MidiTransportEvent> {
        self.shutdown_transport();
        self.sent_feedback.clear();
        let (transport_tx, transport_rx) = mpsc::unbounded_channel();
        match spawn_alsa_transport(
            PortFilter::Enabled(self.enabled_ports.clone()),
            transport_tx,
        ) {
            Ok((handle, ports)) => {
                self.transport = Some(handle);
                self.discovered_ports = ports;
                self.available = true;
            }
            Err(reason) => {
                warn!(
                    reason = %reason,
                    "ALSA MIDI unavailable; MIDI service running in unavailable mode"
                );
                self.discovered_ports.clear();
                self.available = false;
            }
        }
        transport_rx
    }

    fn expect_own_events(&mut self, topics: &[EventTopic]) {
        for &topic in topics {
            *self.own_events.entry(topic).or_insert(0) += 1;
        }
    }

    /// Starts MIDI Learn, cancelling any active surface-capture session it would compete with.
    fn begin_learn(
        &mut self,
        binding_id: Option<String>,
        action: Option<MidiAction>,
    ) -> Result<(), String> {
        self.router.start_learn(binding_id, action)?;
        self.capture = None;
        self.discovered.clear();
        self.last_capture = None;
        Ok(())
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
            surfaces: self.router.surfaces().to_vec(),
            surface_templates: surface::templates(&self.store),
            capture: self.capture.as_ref().map(|c| MidiCaptureState {
                surface_id: c.surface_id.clone(),
                control_id: c.control_id.clone(),
            }),
            last_capture: self.last_capture.clone(),
            layer: self.router.layer(),
        }
    }

    /// Enables (and remembers) any discovered port a surface recognises by `port_match` or
    /// `device`, so a known controller works as soon as it is plugged in.
    fn enable_recognised_ports(&mut self) {
        let mut added = false;
        for port in &self.discovered_ports {
            let known = self.router.surfaces().iter().any(|s| {
                s.device
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(&port.name))
                    || s.port_match
                        .as_deref()
                        .is_some_and(|g| port_glob_matches(g, &port.name))
            });
            let enabled = self
                .enabled_ports
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&port.name));
            if known && !enabled {
                info!(port = %port.name, "auto-enabling MIDI port recognised by a surface");
                self.enabled_ports.push(port.name.clone());
                added = true;
            }
        }
        if added {
            if let Err(err) = self.persist_config() {
                warn!(error = %err, "failed to persist auto-enabled MIDI port");
            }
            self.sync_transport_ports();
        }
    }

    /// Writes a capture into its surface, persists, and moves the session on. Returns `true`
    /// when the surface changed.
    fn apply_capture(&mut self, captured: &capture::Captured) -> bool {
        let Some(session) = self.capture.as_ref() else {
            return false;
        };
        let surface_id = session.surface_id.clone();
        let target = session.control_id.clone();
        let Some(mut surface) = self
            .router
            .surfaces()
            .iter()
            .find(|s| s.id == surface_id)
            .cloned()
        else {
            self.capture = None;
            return false;
        };
        let prev = self.router.snapshot();
        let control_id = if let Some(id) = target {
            if !surface::apply_capture(&mut surface, &id, &captured.port_name, captured.detected) {
                self.capture = None;
                return false;
            }
            // Walk mode captures one control; the client starts the next one.
            self.capture = None;
            id
        } else {
            let id = surface::add_discovered(
                &mut surface,
                &mut self.discovered,
                &captured.port_name,
                captured.detected,
            );
            if let Some(active) = self.capture.as_mut() {
                active.ignore(captured.detected.matcher);
            }
            id
        };
        self.router.upsert_surface(&surface);
        if let Err(err) = self.persist_config() {
            warn!(error = %err, "failed to persist captured surface control");
            self.router.restore(prev);
            return false;
        }
        self.capture_seq = self.capture_seq.wrapping_add(1);
        self.last_capture = Some(MidiCaptureEvent {
            seq: self.capture_seq,
            surface_id,
            control_id,
            detected: captured.detected,
        });
        true
    }

    /// Sends feedback values that changed since they were last sent. `sources` are the
    /// matchers of the controls that just moved: absolute faders and pots are not echoed back
    /// to themselves, so a motor never fights the hand moving it.
    fn refresh_feedback(&mut self, sources: &[MidiMatcher]) {
        let Some(handle) = self.transport.as_ref() else {
            return;
        };
        let outs = feedback_messages(
            self.router.surfaces(),
            self.router.bindings(),
            self.router.layer(),
            &self.mixer,
        );
        for out in outs {
            if out.absolute_continuous && out.input.is_some_and(|m| sources.contains(&m)) {
                continue;
            }
            let value = feedback_value(out.message);
            let ports: Vec<String> = match out.device {
                Some(d) => vec![d.to_owned()],
                None => self.enabled_ports.clone(),
            };
            for port_name in ports {
                let key = (port_name.clone(), out.message.matcher());
                if self.sent_feedback.get(&key) == Some(&value) {
                    continue;
                }
                self.sent_feedback.insert(key, value);
                drop(handle.cmd_tx.send(MidiTransportCommand::Send {
                    port_name,
                    message: out.message,
                }));
            }
        }
    }

    /// Re-reads mute/solo/mono after a button toggled one, without disturbing fader pickup.
    async fn refresh_toggle_state(&mut self, client: &KlangClient) {
        if let Ok(virtuals) = client.list_virtual().await {
            for v in virtuals {
                self.mixer.mutes.insert(v.id.clone(), v.muted);
                self.mixer.solos.insert(v.id.clone(), v.solo);
                self.mixer.monos.insert(v.id, v.mono);
            }
        }
        if let Ok(nodes) = client.list_nodes(&ListNodesParams::default()).await {
            for n in nodes {
                self.mixer.mutes.insert(n.id.0.to_string(), n.muted);
                self.mixer.mutes.insert(n.name, n.muted);
            }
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
        let mut dsp_slots = HashMap::new();
        let mut dsp_params = HashMap::new();
        let mut mixer = MixerSnapshot::default();

        if let Ok(snap) = client.snapshot().await {
            for v in snap.virtual_nodes {
                gains.insert(v.id.clone(), v.gain_db.get());
                pans.insert(v.id.clone(), v.pan.get());
                mixer.mutes.insert(v.id.clone(), v.muted);
                mixer.solos.insert(v.id.clone(), v.solo);
                mixer.monos.insert(v.id.clone(), v.mono);
                for slot in v.dsp_chain {
                    collect_dsp_param_values(&v.id, &slot.slot_id, &slot.effect, &mut dsp_params);
                    dsp_slots.insert((v.id.clone(), slot.slot_id), slot.effect);
                }
            }
            for n in snap.nodes {
                gains.insert(n.id.0.to_string(), n.gain_db.get());
                mixer.mutes.insert(n.id.0.to_string(), n.muted);
                // Bindings may also target a device by `node.name`.
                gains.insert(n.name.clone(), n.gain_db.get());
                mixer.mutes.insert(n.name, n.muted);
            }
            let extra_targets: Vec<String> = self
                .router
                .bindings()
                .iter()
                .filter_map(|b| {
                    if let MidiAction::DspParam { target, .. } = &b.action
                        && !dsp_slots.keys().any(|(t, _)| t == target)
                    {
                        Some(target.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for target in extra_targets {
                if let Ok(chain) = client
                    .get_dsp_chain(&TargetNodeParams {
                        target: target.clone(),
                    })
                    .await
                {
                    for slot in chain {
                        collect_dsp_param_values(
                            &target,
                            &slot.slot_id,
                            &slot.effect,
                            &mut dsp_params,
                        );
                        dsp_slots.insert((target.clone(), slot.slot_id), slot.effect);
                    }
                }
            }
        } else {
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
        }

        self.dsp_slots = dsp_slots;
        mixer.gains.clone_from(&gains);
        mixer.pans.clone_from(&pans);
        self.mixer = mixer;
        self.router.sync_software_state(gains, pans, dsp_params);
        self.refresh_feedback(&[]);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "dispatches every MidiDispatch variant to klangd RPCs"
    )]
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
                    Ok(()) => {
                        self.router.confirm_gain(&target, gain_db);
                        self.expect_own_events(&[EventTopic::Mixer, EventTopic::History]);
                    }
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
                    Ok(()) => {
                        self.router.confirm_pan(&target, pan);
                        self.expect_own_events(&[EventTopic::Mixer, EventTopic::History]);
                    }
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_pan failed"),
                }
            }
            MidiDispatch::SetMute { target, action } => {
                match client
                    .set_mute(&ToggleTargetParams {
                        target: target.clone(),
                        action,
                    })
                    .await
                {
                    Ok(()) => self.expect_own_events(&[EventTopic::Mixer, EventTopic::History]),
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_mute failed"),
                }
            }
            MidiDispatch::SetSolo { target, action } => {
                match client
                    .set_solo(&ToggleTargetParams {
                        target: target.clone(),
                        action,
                    })
                    .await
                {
                    Ok(()) => self.expect_own_events(&[EventTopic::Mixer, EventTopic::History]),
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_solo failed"),
                }
            }
            MidiDispatch::SetMono { target, action } => {
                match client
                    .set_mono(&ToggleTargetParams {
                        target: target.clone(),
                        action,
                    })
                    .await
                {
                    Ok(()) => self.expect_own_events(&[EventTopic::Mixer, EventTopic::History]),
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_mono failed"),
                }
            }
            MidiDispatch::SetDspBypass {
                target,
                slot_id,
                action,
            } => {
                match client
                    .set_bypass(&SetBypassParams {
                        target: target.clone(),
                        slot_id,
                        action,
                    })
                    .await
                {
                    Ok(()) => self.expect_own_events(&[EventTopic::Dsp, EventTopic::History]),
                    Err(err) => debug!(target = %target, error = %err, "MIDI set_bypass failed"),
                }
            }
            MidiDispatch::SetDspParam {
                target,
                slot_id,
                param,
                value,
            } => {
                let key = (target.clone(), slot_id.clone());
                if !self.dsp_slots.contains_key(&key) {
                    self.sync_software_state(client).await;
                }
                let Some(mut effect) = self.dsp_slots.get(&key).cloned() else {
                    debug!(target = %target, slot_id = %slot_id, "MIDI dsp_param slot not found");
                    return;
                };
                if !apply_dsp_param(&mut effect, &param, value) {
                    debug!(target = %target, slot_id = %slot_id, param = %param, "MIDI dsp_param unsupported parameter");
                    return;
                }
                match client
                    .update_effect(&UpdateEffectParams {
                        target: target.clone(),
                        slot_id: slot_id.clone(),
                        effect: effect.clone(),
                    })
                    .await
                {
                    Ok(_) => {
                        self.dsp_slots.insert(key, effect);
                        self.router
                            .confirm_dsp_param(&target, &slot_id, &param, value);
                        self.expect_own_events(&[EventTopic::Dsp, EventTopic::History]);
                    }
                    Err(err) => {
                        debug!(target = %target, slot_id = %slot_id, param = %param, error = %err, "MIDI dsp_param update failed");
                    }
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
        match req.method.as_str() {
            method::MIDI_STATE => (
                RpcResponse::from_serializable(req.id, &self.snapshot()),
                false,
            ),

            method::MIDI_SET_PORT_ENABLED => {
                let params: SetMidiPortParams = parse_params!(req, SetMidiPortParams);
                if params.port_id.trim().is_empty() {
                    return (
                        RpcResponse::err(
                            Some(req.id),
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
                            Some(req.id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                self.sync_transport_ports();
                (
                    RpcResponse::from_serializable(req.id, &self.snapshot()),
                    true,
                )
            }

            method::MIDI_ADD_BINDING => {
                let params: AddMidiBindingParams = parse_params!(req, AddMidiBindingParams);
                let binding = MidiBinding {
                    id: self.router.next_binding_id(),
                    label: params.label,
                    enabled: params.enabled,
                    device: params.device,
                    matcher: params.matcher,
                    action: params.action,
                    control: None,
                    layer: 0,
                    input: klang_protocol::MidiInputMode::Absolute,
                };
                if let Err(err) = validate_binding(&binding) {
                    return (
                        RpcResponse::err(
                            Some(req.id),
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
                            Some(req.id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (RpcResponse::from_serializable(req.id, &added), true)
            }

            method::MIDI_UPDATE_BINDING => {
                let binding: MidiBinding = parse_params!(req, MidiBinding);
                if let Err(err) = validate_binding(&binding) {
                    return (
                        RpcResponse::err(
                            Some(req.id),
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
                            Some(req.id),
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
                            Some(req.id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (RpcResponse::from_serializable(req.id, &updated), true)
            }

            method::MIDI_REMOVE_BINDING => {
                let params: MidiBindingIdParams = parse_params!(req, MidiBindingIdParams);
                let prev = self.router.bindings().to_vec();
                if !self.router.remove_binding(&params.id) {
                    return (
                        RpcResponse::err(
                            Some(req.id),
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
                            Some(req.id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (RpcResponse::ok_value(req.id, json!({ "ok": true })), true)
            }

            method::MIDI_LEARN_START => {
                let params: StartMidiLearnParams = parse_params!(req, StartMidiLearnParams);
                if let Some(action) = &params.action
                    && let Err(err) = validate_action(action)
                {
                    return invalid(req.id, err);
                }
                if let Err(err) = self.begin_learn(params.binding_id, params.action) {
                    return invalid(req.id, err);
                }
                (
                    RpcResponse::from_serializable(req.id, &self.snapshot()),
                    true,
                )
            }

            method::MIDI_LEARN_CANCEL => {
                self.router.cancel_learn();
                (
                    RpcResponse::from_serializable(req.id, &self.snapshot()),
                    true,
                )
            }

            method::MIDI_SET_CONFIG => {
                let params: SetMidiConfigParams = parse_params!(req, SetMidiConfigParams);
                let prev_deadband = self.router.idle_deadband();
                if let Some(deadband) = params.idle_deadband {
                    if deadband > MAX_MIDI_IDLE_DEADBAND {
                        return (
                            RpcResponse::err(
                                Some(req.id),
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
                            Some(req.id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (
                    RpcResponse::from_serializable(req.id, &self.snapshot()),
                    true,
                )
            }

            method::MIDI_LOAD_PRESET => {
                let params: LoadMidiPresetParams = parse_params!(req, LoadMidiPresetParams);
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
                            Some(req.id),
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
                            Some(req.id),
                            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err),
                        ),
                        false,
                    );
                }
                (
                    RpcResponse::from_serializable(req.id, &self.snapshot()),
                    true,
                )
            }

            method::MIDI_SAVE_SURFACE
            | method::MIDI_REMOVE_SURFACE
            | method::MIDI_CAPTURE_START
            | method::MIDI_CAPTURE_CANCEL
            | method::MIDI_ASSIGN_CONTROLS
            | method::MIDI_EXPORT_SURFACE
            | method::MIDI_IMPORT_SURFACE => self.handle_surface_rpc(&req),

            other => (
                RpcResponse::err(
                    Some(req.id),
                    RpcError::new(
                        RpcErrorCode::METHOD_NOT_FOUND,
                        format!("unknown method: {other}"),
                    ),
                ),
                false,
            ),
        }
    }

    /// Persists after a surface/binding mutation, rolling both back if saving fails.
    fn commit_or_rollback(
        &mut self,
        id: klang_protocol::RequestId,
        prev: RouterSnapshot,
    ) -> (RpcResponse, bool) {
        if let Err(err) = self.persist_config() {
            self.router.restore(prev);
            return internal(id, err);
        }
        self.enable_recognised_ports();
        self.refresh_feedback(&[]);
        (RpcResponse::from_serializable(id, &self.snapshot()), true)
    }

    /// `midi.*` surface methods: surfaces, capture sessions, control assignment, import/export.
    #[expect(
        clippy::too_many_lines,
        reason = "one dispatch table for the seven surface methods"
    )]
    fn handle_surface_rpc(&mut self, req: &RpcRequest) -> (RpcResponse, bool) {
        let id = req.id.clone();
        let prev = self.router.snapshot();
        match req.method.as_str() {
            method::MIDI_SAVE_SURFACE => {
                let surface: MidiSurface = parse_params!(req, MidiSurface);
                if let Err(err) = validate_surface(&surface) {
                    return invalid(id, err);
                }
                if let Some(c) = &self.capture
                    && c.surface_id == surface.id
                    && c.control_id
                        .as_deref()
                        .is_some_and(|cid| surface.control(cid).is_none())
                {
                    self.capture = None;
                }
                self.router.upsert_surface(&surface);
                self.commit_or_rollback(id, prev)
            }

            method::MIDI_REMOVE_SURFACE => {
                let params: MidiSurfaceIdParams = parse_params!(req, MidiSurfaceIdParams);
                if !self.router.remove_surface(&params.id) {
                    return not_found(id, format!("unknown MIDI surface {:?}", params.id));
                }
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|c| c.surface_id == params.id)
                {
                    self.capture = None;
                    self.discovered.clear();
                }
                self.commit_or_rollback(id, prev)
            }

            method::MIDI_CAPTURE_START => {
                let params: StartMidiCaptureParams = parse_params!(req, StartMidiCaptureParams);
                let Some(surface) = self
                    .router
                    .surfaces()
                    .iter()
                    .find(|s| s.id == params.surface_id)
                else {
                    return not_found(id, format!("unknown MIDI surface {:?}", params.surface_id));
                };
                if let Some(cid) = &params.control_id
                    && surface.control(cid).is_none()
                {
                    return not_found(id, format!("unknown control {cid:?} on {:?}", surface.id));
                }
                let ignore = surface::confirmed_matchers(surface, params.control_id.as_deref());
                self.router.cancel_learn();
                if params.control_id.is_none() {
                    self.discovered.clear();
                }
                self.capture = Some(CaptureSession::new(
                    params.surface_id,
                    params.control_id,
                    ignore,
                ));
                (RpcResponse::from_serializable(id, &self.snapshot()), true)
            }

            method::MIDI_CAPTURE_CANCEL => {
                self.capture = None;
                self.discovered.clear();
                (RpcResponse::from_serializable(id, &self.snapshot()), true)
            }

            method::MIDI_ASSIGN_CONTROLS => {
                let params: AssignMidiControlsParams = parse_params!(req, AssignMidiControlsParams);
                for a in &params.assignments {
                    if a.layer > MAX_MIDI_LAYER {
                        return invalid(
                            id,
                            format!(
                                "layer {} out of range (expected 0..={MAX_MIDI_LAYER})",
                                a.layer
                            ),
                        );
                    }
                    if let Some(action) = &a.action
                        && let Err(err) = validate_action(action)
                    {
                        return invalid(id, err);
                    }
                    let Some(surface) =
                        self.router.surfaces().iter().find(|s| s.id == a.surface_id)
                    else {
                        return not_found(id, format!("unknown MIDI surface {:?}", a.surface_id));
                    };
                    let Some(control) = surface.control(&a.control_id) else {
                        return not_found(
                            id,
                            format!("unknown control {:?} on {:?}", a.control_id, a.surface_id),
                        );
                    };
                    if control.matcher.is_none() && a.action.is_some() {
                        return invalid(
                            id,
                            format!("control {:?} has not been learned yet", a.control_id),
                        );
                    }
                }
                for a in params.assignments {
                    self.router.assign_control(
                        &MidiControlRef {
                            surface: a.surface_id,
                            control: a.control_id,
                        },
                        a.layer,
                        a.action,
                    );
                }
                self.commit_or_rollback(id, prev)
            }

            method::MIDI_EXPORT_SURFACE => {
                let params: MidiSurfaceIdParams = parse_params!(req, MidiSurfaceIdParams);
                let Some(surface) = self.router.surfaces().iter().find(|s| s.id == params.id)
                else {
                    return not_found(id, format!("unknown MIDI surface {:?}", params.id));
                };
                let serialized = match self.router.surface_description(&surface.id) {
                    Some(description) => {
                        surface_to_toml_with_description(surface, Some(description))
                    }
                    None => surface_to_toml(surface),
                };
                match serialized {
                    Ok(toml) => (
                        RpcResponse::from_serializable(id, &MidiSurfaceFile { toml }),
                        false,
                    ),
                    Err(err) => internal(id, err),
                }
            }

            method::MIDI_IMPORT_SURFACE => {
                let params: MidiSurfaceFile = parse_params!(req, MidiSurfaceFile);
                let (mut surface, description) =
                    match surface_from_toml_with_description(&params.toml) {
                        Ok(parsed) => parsed,
                        Err(err) => return invalid(id, err),
                    };
                // Never overwrite an existing surface on import: pick a free ID.
                let base = surface.id.clone();
                let mut n = 2;
                while self.router.surfaces().iter().any(|s| s.id == surface.id) {
                    surface.id = format!("{base}-{n}");
                    n += 1;
                }
                self.router.upsert_surface(&surface);
                self.router
                    .set_surface_description(&surface.id, description);
                self.commit_or_rollback(id, prev)
            }

            other => not_found(id, format!("unknown method: {other}")),
        }
    }
}

const fn feedback_value(message: MidiMessage) -> u8 {
    match message {
        MidiMessage::ControlChange { value, .. } => value,
        MidiMessage::NoteOn { velocity, .. } => velocity,
        MidiMessage::NoteOff { .. }
        | MidiMessage::ProgramChange { .. }
        | MidiMessage::PitchBend { .. } => 0,
    }
}

fn invalid(id: klang_protocol::RequestId, msg: impl Into<String>) -> (RpcResponse, bool) {
    (
        RpcResponse::err(
            Some(id),
            RpcError::new(RpcErrorCode::INVALID_PARAMS, msg.into()),
        ),
        false,
    )
}

fn not_found(id: klang_protocol::RequestId, msg: impl Into<String>) -> (RpcResponse, bool) {
    (
        RpcResponse::err(Some(id), RpcError::new(RpcErrorCode::NOT_FOUND, msg.into())),
        false,
    )
}

fn internal(id: klang_protocol::RequestId, msg: impl Into<String>) -> (RpcResponse, bool) {
    (
        RpcResponse::err(
            Some(id),
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, msg.into()),
        ),
        false,
    )
}

/// Stable descriptor ID for a built-in effect variant, or `None` for external plugins.
fn effect_descriptor_id(effect: &DspEffectParams) -> Option<&'static str> {
    match effect {
        DspEffectParams::ParametricEq { .. } => Some("parametric_eq"),
        DspEffectParams::NoiseSuppression { .. } => Some("noise_suppression"),
        DspEffectParams::NoiseGate { .. } => Some("noise_gate"),
        DspEffectParams::Compressor { .. } => Some("compressor"),
        DspEffectParams::Limiter { .. } => Some("limiter"),
        DspEffectParams::DeEsser { .. } => Some("de_esser"),
        DspEffectParams::Crossfeed { .. } => Some("crossfeed"),
        DspEffectParams::StereoTools { .. } => Some("stereo_tools"),
        DspEffectParams::SignalGenerator { .. } => Some("signal_generator"),
        DspEffectParams::Loudness { .. } => Some("loudness"),
        DspEffectParams::MultibandCompressor { .. } => Some("multiband_compressor"),
        DspEffectParams::Convolver { .. } => Some("convolver"),
        DspEffectParams::SidechainDucker { .. } => Some("sidechain_ducker"),
        DspEffectParams::Crossover { .. } => Some("crossover"),
        DspEffectParams::External { .. } => None,
    }
}

fn store_dsp_param(
    out: &mut HashMap<(String, String, String), f32>,
    target: &str,
    slot_id: &str,
    param: impl Into<String>,
    value: f32,
) {
    out.insert((target.to_owned(), slot_id.to_owned(), param.into()), value);
}

#[expect(
    clippy::too_many_lines,
    reason = "collects descriptor-backed current values across all effect variants"
)]
fn collect_dsp_param_values(
    target: &str,
    slot_id: &str,
    effect: &DspEffectParams,
    out: &mut HashMap<(String, String, String), f32>,
) {
    let put = |out_map: &mut HashMap<(String, String, String), f32>, param: &str, value: f32| {
        store_dsp_param(out_map, target, slot_id, param, value);
    };
    match effect {
        DspEffectParams::ParametricEq { preamp_db, bands } => {
            put(out, "preamp_db", preamp_db.get());
            for (idx, band) in bands.iter().enumerate() {
                store_dsp_param(
                    out,
                    target,
                    slot_id,
                    format!("band.{idx}.gain_db"),
                    band.gain_db.get(),
                );
                store_dsp_param(
                    out,
                    target,
                    slot_id,
                    format!("band.{idx}.freq_hz"),
                    band.freq_hz,
                );
                store_dsp_param(out, target, slot_id, format!("band.{idx}.q"), band.q);
            }
        }
        DspEffectParams::NoiseSuppression { vad_threshold, mix } => {
            put(out, "vad_threshold", *vad_threshold);
            put(out, "mix", *mix);
        }
        DspEffectParams::NoiseGate {
            threshold_db,
            ratio,
            attack_ms,
            hold_ms,
            release_ms,
        } => {
            put(out, "threshold_db", threshold_db.get());
            put(out, "ratio", *ratio);
            put(out, "attack_ms", *attack_ms);
            put(out, "hold_ms", *hold_ms);
            put(out, "release_ms", *release_ms);
        }
        DspEffectParams::Compressor {
            threshold_db,
            ratio,
            knee_db,
            attack_ms,
            release_ms,
            makeup_db,
        } => {
            put(out, "threshold_db", threshold_db.get());
            put(out, "ratio", *ratio);
            put(out, "knee_db", *knee_db);
            put(out, "attack_ms", *attack_ms);
            put(out, "release_ms", *release_ms);
            put(out, "makeup_db", makeup_db.get());
        }
        DspEffectParams::Limiter {
            ceiling_db,
            release_ms,
        } => {
            put(out, "ceiling_db", ceiling_db.get());
            put(out, "release_ms", *release_ms);
        }
        DspEffectParams::DeEsser {
            threshold_db,
            freq_hz,
            ratio,
            max_reduction_db,
        } => {
            put(out, "threshold_db", threshold_db.get());
            put(out, "freq_hz", *freq_hz);
            put(out, "ratio", *ratio);
            put(out, "max_reduction_db", *max_reduction_db);
        }
        DspEffectParams::Crossfeed { fcut_hz, feed_db } => {
            put(out, "fcut_hz", *fcut_hz);
            put(out, "feed_db", *feed_db);
        }
        DspEffectParams::StereoTools { width, .. } => {
            put(out, "width", *width);
        }
        DspEffectParams::SignalGenerator {
            freq_hz, level_db, ..
        } => {
            put(out, "freq_hz", *freq_hz);
            put(out, "level_db", level_db.get());
        }
        DspEffectParams::Loudness {
            target_lufs,
            max_boost_db,
        } => {
            put(out, "target_lufs", *target_lufs);
            put(out, "max_boost_db", *max_boost_db);
        }
        DspEffectParams::MultibandCompressor {
            low_crossover_hz,
            high_crossover_hz,
            threshold_db,
            ratio,
            makeup_db,
        } => {
            put(out, "low_crossover_hz", *low_crossover_hz);
            put(out, "high_crossover_hz", *high_crossover_hz);
            put(out, "threshold_db", threshold_db.get());
            put(out, "ratio", *ratio);
            put(out, "makeup_db", makeup_db.get());
        }
        DspEffectParams::Convolver { gain_db, mix, .. } => {
            put(out, "gain_db", gain_db.get());
            put(out, "mix", *mix);
        }
        DspEffectParams::SidechainDucker {
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
            ..
        } => {
            put(out, "threshold_db", threshold_db.get());
            put(out, "reduction_db", reduction_db.get());
            put(out, "attack_ms", *attack_ms);
            put(out, "release_ms", *release_ms);
        }
        DspEffectParams::Crossover {
            crossover_hz,
            low_gain_db,
            high_gain_db,
            ..
        } => {
            put(out, "crossover_hz", *crossover_hz);
            put(out, "low_gain_db", low_gain_db.get());
            put(out, "high_gain_db", high_gain_db.get());
        }
        DspEffectParams::External { .. } => {}
    }
}

fn descriptor_clamped(effect_id: &str, param: &str, value: f32) -> Option<f32> {
    if !value.is_finite() {
        return None;
    }
    klang_dsp::builtin::parameter(effect_id, param).map(|descriptor| descriptor.clamp(value))
}

fn set_descriptor_f32(slot: &mut f32, effect_id: &str, param: &str, value: f32) -> bool {
    let Some(clamped) = descriptor_clamped(effect_id, param, value) else {
        return false;
    };
    *slot = clamped;
    true
}

fn set_descriptor_db(slot: &mut Decibels, effect_id: &str, param: &str, value: f32) -> bool {
    let Some(clamped) = descriptor_clamped(effect_id, param, value) else {
        return false;
    };
    let Ok(db) = Decibels::new(clamped) else {
        return false;
    };
    *slot = db;
    true
}

#[expect(
    clippy::too_many_lines,
    reason = "maps MIDI dsp_param names across built-in DspEffectParams variants"
)]
fn apply_dsp_param(effect: &mut DspEffectParams, param: &str, value: f32) -> bool {
    if !value.is_finite() {
        return false;
    }
    let Some(effect_id) = effect_descriptor_id(effect) else {
        return false;
    };
    match effect {
        DspEffectParams::ParametricEq { preamp_db, bands } => {
            if param == "preamp_db" {
                return set_descriptor_db(preamp_db, effect_id, param, value);
            }
            if let Some(rest) = param.strip_prefix("band.")
                && let Some((idx_str, field)) = rest.split_once('.')
                && let Ok(idx) = idx_str.parse::<usize>()
                && let Some(band) = bands.get_mut(idx)
            {
                match field {
                    "gain_db" => {
                        let Ok(db) = Decibels::new(value.clamp(-24.0, 24.0)) else {
                            return false;
                        };
                        band.gain_db = db;
                        return true;
                    }
                    "freq_hz" => {
                        band.freq_hz = value.clamp(20.0, 20_000.0);
                        return true;
                    }
                    "q" => {
                        band.q = value.clamp(0.1, 24.0);
                        return true;
                    }
                    _ => return false,
                }
            }
            false
        }
        DspEffectParams::NoiseSuppression { vad_threshold, mix } => match param {
            "vad_threshold" => set_descriptor_f32(vad_threshold, effect_id, param, value),
            "mix" => set_descriptor_f32(mix, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::NoiseGate {
            threshold_db,
            ratio,
            attack_ms,
            hold_ms,
            release_ms,
        } => match param {
            "threshold_db" => set_descriptor_db(threshold_db, effect_id, param, value),
            "ratio" => set_descriptor_f32(ratio, effect_id, param, value),
            "attack_ms" => set_descriptor_f32(attack_ms, effect_id, param, value),
            "hold_ms" => set_descriptor_f32(hold_ms, effect_id, param, value),
            "release_ms" => set_descriptor_f32(release_ms, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::Compressor {
            threshold_db,
            ratio,
            knee_db,
            attack_ms,
            release_ms,
            makeup_db,
        } => match param {
            "threshold_db" => set_descriptor_db(threshold_db, effect_id, param, value),
            "ratio" => set_descriptor_f32(ratio, effect_id, param, value),
            "knee_db" => set_descriptor_f32(knee_db, effect_id, param, value),
            "attack_ms" => set_descriptor_f32(attack_ms, effect_id, param, value),
            "release_ms" => set_descriptor_f32(release_ms, effect_id, param, value),
            "makeup_db" => set_descriptor_db(makeup_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::Limiter {
            ceiling_db,
            release_ms,
        } => match param {
            "ceiling_db" => set_descriptor_db(ceiling_db, effect_id, param, value),
            "release_ms" => set_descriptor_f32(release_ms, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::DeEsser {
            freq_hz,
            threshold_db,
            ratio,
            max_reduction_db,
        } => match param {
            "freq_hz" => set_descriptor_f32(freq_hz, effect_id, param, value),
            "threshold_db" => set_descriptor_db(threshold_db, effect_id, param, value),
            "ratio" => set_descriptor_f32(ratio, effect_id, param, value),
            "max_reduction_db" => set_descriptor_f32(max_reduction_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::Crossfeed { fcut_hz, feed_db } => match param {
            "fcut_hz" => set_descriptor_f32(fcut_hz, effect_id, param, value),
            "feed_db" => set_descriptor_f32(feed_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::StereoTools { width, .. } => match param {
            "width" => set_descriptor_f32(width, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::SignalGenerator {
            freq_hz, level_db, ..
        } => match param {
            "freq_hz" => set_descriptor_f32(freq_hz, effect_id, param, value),
            "level_db" => set_descriptor_db(level_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::Loudness {
            target_lufs,
            max_boost_db,
        } => match param {
            "target_lufs" => set_descriptor_f32(target_lufs, effect_id, param, value),
            "max_boost_db" => set_descriptor_f32(max_boost_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::MultibandCompressor {
            low_crossover_hz,
            high_crossover_hz,
            threshold_db,
            ratio,
            makeup_db,
        } => match param {
            "low_crossover_hz" => set_descriptor_f32(low_crossover_hz, effect_id, param, value),
            "high_crossover_hz" => set_descriptor_f32(high_crossover_hz, effect_id, param, value),
            "threshold_db" => set_descriptor_db(threshold_db, effect_id, param, value),
            "ratio" => set_descriptor_f32(ratio, effect_id, param, value),
            "makeup_db" => set_descriptor_db(makeup_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::Convolver { gain_db, mix, .. } => match param {
            "gain_db" => set_descriptor_db(gain_db, effect_id, param, value),
            "mix" => set_descriptor_f32(mix, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::SidechainDucker {
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
            ..
        } => match param {
            "threshold_db" => set_descriptor_db(threshold_db, effect_id, param, value),
            "reduction_db" => set_descriptor_db(reduction_db, effect_id, param, value),
            "attack_ms" => set_descriptor_f32(attack_ms, effect_id, param, value),
            "release_ms" => set_descriptor_f32(release_ms, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::Crossover {
            crossover_hz,
            low_gain_db,
            high_gain_db,
            ..
        } => match param {
            "crossover_hz" => set_descriptor_f32(crossover_hz, effect_id, param, value),
            "low_gain_db" => set_descriptor_db(low_gain_db, effect_id, param, value),
            "high_gain_db" => set_descriptor_db(high_gain_db, effect_id, param, value),
            _ => false,
        },
        DspEffectParams::External { .. } => false,
    }
}

#[cfg(test)]
mod tests;
