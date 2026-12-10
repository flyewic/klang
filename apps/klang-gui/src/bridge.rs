//! Async background bridge connecting `klang-gui` to `klangd`'s `control.sock` and
//! `telemetry.sock` over `klang-client` without blocking the CPUI render thread.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpui::Waker;
use klang_client::{ClientConfig, ClientError, KlangClient, TelemetryClient};
use klang_protocol::{
    AddEffectParams, AssignAppParams, AssignMidiControlsParams, ClientSource, CreateVirtualParams,
    DaemonSnapshot, Decibels, DeleteVirtualParams, DiscoverEasyEffectsParams, DspPluginInfo,
    DspPluginParamInfo, DspPluginParamsRequest, EventNotification, EventTopic, GlobalSettings,
    HistoryEntry, ImportAutoEqParams, ImportEasyEffectsPresetParams, ImportProfileParams,
    LinkParams, ListPortsParams, LoadMidiPresetParams, MidiBindingIdParams, MidiState,
    MidiSurfaceFile, MidiSurfaceIdParams, NodeId, Pan, PortInfo, ProfileNameParams,
    RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams, SetBypassParams, SetGainParams,
    SetMidiConfigParams, SetMidiPortParams, SetPanParams, SettingsImportParams,
    StartMidiCaptureParams, StartMidiLearnParams, TargetNodeParams, TelemetryFrame,
    TelemetrySubscribe, ToggleAction, ToggleTargetParams, UndoRedoParams, UnlinkParams,
    UpdateEffectParams, UpdateGlobalSettingsParams, UpdateVirtualParams,
};
use klang_ui::{PluginKey, TransferCommand, TransferResult, UiCommand, UiState};
use tokio::sync::{broadcast, mpsc as async_mpsc, watch};
use tracing::{debug, warn};

const TELEMETRY_FPS: u8 = 60;
const RECONNECT_DELAY: Duration = Duration::from_millis(750);
/// Settle time before refreshing `midi.state` after `midi` events (caps it near 30 Hz).
const MIDI_REFRESH_INTERVAL: Duration = Duration::from_millis(33);

/// Coalesced latest-only mailbox shared between the background Tokio thread and the UI thread.
///
/// Overwriting `latest_telemetry` and `latest_snapshot` guarantees bounded O(1) memory usage
/// even when the desktop window is minimized or hidden for hours.
/// One coherent daemon state fetch: snapshot plus the side lists the snapshot omits.
struct SnapshotBundle {
    version: String,
    snapshot: Box<DaemonSnapshot>,
    history: Vec<HistoryEntry>,
    ports: Vec<PortInfo>,
    /// `None` when `midi.state` is unavailable (e.g. `klang-control` is not running).
    midi: Option<MidiState>,
    /// `None` when `klangd` does not answer `config.get` (older daemon).
    settings: Option<GlobalSettings>,
}

#[derive(Default)]
struct BridgeMailbox {
    waker: Option<Waker>,
    latest_snapshot: Option<SnapshotBundle>,
    latest_telemetry: Option<TelemetryFrame>,
    latest_midi: Option<MidiState>,
    /// Latest `config.update` answer, newer than the last snapshot's settings.
    latest_settings: Option<GlobalSettings>,
    /// Latest `dsp.plugins.list` answer.
    plugin_scan: Option<Result<Vec<DspPluginInfo>, String>>,
    /// `dsp.plugins.params` answers not yet applied, one per requested plugin.
    plugin_params: Vec<(PluginKey, Result<Vec<DspPluginParamInfo>, String>)>,
    /// Finished file imports and exports, in completion order.
    transfers: Vec<TransferResult>,
    /// Incremented on every disconnect so fast reconnects still reset the UI's plugin cache
    /// and stale detached tasks from the old connection are dropped.
    connection_gen: u64,
    /// Last `connection_gen` applied by `poll_updates()`.
    seen_connection_gen: u64,
    /// Incremented on every `ScanPlugins` and disconnect so pre-rescan `FetchPluginParams`
    /// answers cannot overwrite a fresher scan.
    scan_gen: u64,
    disconnected: bool,
    last_error: Option<String>,
}

impl BridgeMailbox {
    fn wake(&self) {
        if let Some(waker) = &self.waker {
            waker.wake();
        }
    }
}

/// Non-blocking handle owned by the CPUI frame hooks.
#[derive(Clone)]
pub(crate) struct GuiBridge {
    cmd_tx: async_mpsc::UnboundedSender<UiCommand>,
    mailbox: Arc<Mutex<BridgeMailbox>>,
}

impl GuiBridge {
    /// Spawns a dedicated background Tokio runtime thread speaking `control.sock` and
    /// `telemetry.sock`.
    pub(crate) fn spawn(control_socket: PathBuf, telemetry_socket: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = async_mpsc::unbounded_channel();
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        let bg_mailbox = Arc::clone(&mailbox);

        if let Err(err) = thread::Builder::new()
            .name("klang-gui-bridge".to_owned())
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt.block_on(run_bridge(
                        control_socket,
                        telemetry_socket,
                        cmd_rx,
                        bg_mailbox,
                    )),
                    Err(rt_err) => {
                        warn!(error = %rt_err, "failed to create tokio runtime for klang-gui");
                        if let Ok(mut guard) = bg_mailbox.lock() {
                            guard.last_error = Some(format!("GUI bridge runtime error: {rt_err}"));
                            guard.wake();
                        }
                    }
                }
            })
        {
            warn!(error = %err, "failed to spawn klang-gui bridge thread");
            if let Ok(mut guard) = mailbox.lock() {
                guard.last_error = Some(format!("Failed to start GUI bridge: {err}"));
            }
        }

        Self { cmd_tx, mailbox }
    }

    /// Registers `waker` (once) and applies any coalesced snapshots or telemetry into `state`.
    pub(crate) fn poll_updates(&self, state: &mut UiState, waker: Waker) {
        let Ok(mut guard) = self.mailbox.lock() else {
            return;
        };
        if guard.waker.is_none() {
            guard.waker = Some(waker);
        }
        if guard.seen_connection_gen != guard.connection_gen {
            guard.seen_connection_gen = guard.connection_gen;
            state.reset_plugin_cache();
        }
        if let Some(bundle) = guard.latest_snapshot.take() {
            state.daemon_version = bundle.version;
            state.toast = None;
            state.history = bundle.history;
            state.apply_snapshot(*bundle.snapshot);
            state.apply_ports(bundle.ports);
            state.apply_midi(bundle.midi.unwrap_or_default());
            state.settings = bundle.settings;
        }
        if let Some(midi) = guard.latest_midi.take() {
            state.apply_midi(midi);
        }
        if let Some(settings) = guard.latest_settings.take() {
            state.settings = Some(settings);
        }
        if let Some(frame) = guard.latest_telemetry.take() {
            state.apply_telemetry(frame);
        }
        if let Some(scan) = guard.plugin_scan.take() {
            state.apply_plugin_scan(scan);
        }
        for (key, params) in guard.plugin_params.drain(..) {
            state.apply_plugin_params(key, params);
        }
        for result in guard.transfers.drain(..) {
            state.apply_transfer(result);
        }
        if guard.disconnected {
            guard.disconnected = false;
            if let Some(op) = state.transfer.pending {
                state.apply_transfer(TransferResult::Failed {
                    op,
                    error: "Lost the connection to klangd.".to_owned(),
                });
            }
            state.connected = false;
            state.meters.clear();
            state.fft_bins.clear();
            state.toast = Some("Disconnected from klangd, reconnecting...".to_owned());
        }
        if let Some(err) = guard.last_error.take() {
            state.toast = Some(err);
        }
    }

    /// Drains any [`UiCommand`]s emitted during the current frame and sends them immediately.
    pub(crate) fn flush_commands(&self, state: &mut UiState) {
        for cmd in state.drain_commands() {
            drop(self.cmd_tx.send(cmd));
        }
    }
}

async fn run_bridge(
    control_socket: PathBuf,
    telemetry_socket: PathBuf,
    mut cmd_rx: async_mpsc::UnboundedReceiver<UiCommand>,
    mailbox: Arc<Mutex<BridgeMailbox>>,
) {
    let (fft_tx, fft_rx) = watch::channel::<Option<NodeId>>(None);

    let telemetry_mailbox = Arc::clone(&mailbox);
    tokio::spawn(run_telemetry_loop(
        telemetry_socket,
        fft_rx,
        telemetry_mailbox,
    ));

    let mut was_disconnected = false;
    loop {
        // Discard stale offline commands while disconnected, but still honor InspectFft.
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let UiCommand::InspectFft(node_id) = cmd {
                fft_tx.send_replace(node_id);
            }
        }

        let cfg = ClientConfig::new(
            format!("klang-gui/{}", env!("CARGO_PKG_VERSION")),
            ClientSource::Gui,
        )
        .with_socket_path(control_socket.clone());

        let client = match KlangClient::connect(cfg).await {
            Ok(c) => {
                was_disconnected = false;
                c
            }
            Err(err) => {
                debug!(error = %err, "waiting for klangd control socket");
                if !was_disconnected {
                    was_disconnected = true;
                    push_disconnected(&mailbox);
                }
                tokio::time::sleep(RECONNECT_DELAY).await;
                continue;
            }
        };

        let daemon_version = client.hello().daemon_version.clone();

        if let Err(err) = client
            .subscribe(vec![
                EventTopic::Graph,
                EventTopic::Virtual,
                EventTopic::Mixer,
                EventTopic::Dsp,
                EventTopic::Route,
                EventTopic::Profile,
                EventTopic::History,
                EventTopic::Status,
                EventTopic::Midi,
                EventTopic::Services,
            ])
            .await
        {
            warn!(error = %err, "events.subscribe failed; reconnecting");
            push_disconnected(&mailbox);
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        }

        if let Err(err) = fetch_and_push_snapshot(&client, &daemon_version, &mailbox).await {
            warn!(error = %err, "initial system.snapshot failed; reconnecting");
            push_disconnected(&mailbox);
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        }

        let mut events = client.events();
        loop {
            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        return;
                    };
                    if !handle_client_command(&client, &daemon_version, cmd, &mut cmd_rx, &fft_tx, &mailbox).await {
                        break;
                    }
                }
                ev = events.recv() => {
                    if !handle_event(&client, &daemon_version, ev, &mut events, &mailbox).await {
                        break;
                    }
                }
            }
        }

        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

/// Refreshes state after a daemon event; returns `false` when the connection must be rebuilt.
async fn handle_event(
    client: &KlangClient,
    daemon_version: &str,
    ev: Result<EventNotification, broadcast::error::RecvError>,
    events: &mut broadcast::Receiver<EventNotification>,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> bool {
    let result = match ev {
        Ok(first) if first.topic == EventTopic::Midi || first.topic == EventTopic::Services => {
            // MIDI activity is frequent (one event per fader tick): let a burst settle so the
            // refresh rate stays near the display rate, then refresh only MIDI state unless the
            // burst also touched the graph.
            if first.topic == EventTopic::Midi {
                tokio::time::sleep(MIDI_REFRESH_INTERVAL).await;
            }
            let mut graph_changed = false;
            while let Ok(next) = events.try_recv() {
                graph_changed |=
                    next.topic != EventTopic::Midi && next.topic != EventTopic::Services;
            }
            if graph_changed {
                fetch_and_push_snapshot(client, daemon_version, mailbox).await
            } else {
                refresh_midi(client, mailbox).await
            }
        }
        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
            while events.try_recv().is_ok() {}
            fetch_and_push_snapshot(client, daemon_version, mailbox).await
        }
        Err(broadcast::error::RecvError::Closed) => {
            push_disconnected(mailbox);
            return false;
        }
    };
    if let Err(err) = result {
        warn!(error = %err, "state refresh after event failed; reconnecting");
        push_disconnected(mailbox);
        return false;
    }
    true
}

async fn handle_client_command(
    client: &KlangClient,
    daemon_version: &str,
    mut cmd: UiCommand,
    cmd_rx: &mut async_mpsc::UnboundedReceiver<UiCommand>,
    fft_tx: &watch::Sender<Option<NodeId>>,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> bool {
    if let Some(key) = coalesce_key(&cmd) {
        while let Ok(next) = cmd_rx.try_recv() {
            if coalesce_key(&next).as_ref() == Some(&key) {
                cmd = next;
            } else if let UiCommand::InspectFft(node_id) = next {
                fft_tx.send_replace(node_id);
            } else {
                if let Err(err) = dispatch_command(client, cmd, mailbox).await {
                    if !matches!(err, ClientError::Rpc(_) | ClientError::Protocol(_)) {
                        warn!(error = %err, "GUI bridge transport lost; reconnecting");
                        push_disconnected(mailbox);
                        return false;
                    }
                    push_error(mailbox, err.to_string());
                }
                cmd = next;
                break;
            }
        }
    }
    if let UiCommand::InspectFft(node_id) = cmd {
        fft_tx.send_replace(node_id);
        return true;
    }
    let force_refresh = matches!(cmd, UiCommand::Refresh);
    if let Err(err) = dispatch_command(client, cmd, mailbox).await {
        if !matches!(err, ClientError::Rpc(_) | ClientError::Protocol(_)) {
            warn!(error = %err, "GUI bridge transport lost; reconnecting");
            push_disconnected(mailbox);
            return false;
        }
        warn!(error = %err, "GUI command failed");
        push_error(mailbox, err.to_string());
    } else if force_refresh
        && let Err(err) = fetch_and_push_snapshot(client, daemon_version, mailbox).await
    {
        warn!(error = %err, "snapshot refresh failed; reconnecting");
        push_disconnected(mailbox);
        return false;
    }
    true
}

/// Continuous edits (fader, pan, and effect-parameter drags) where only the latest value per
/// target matters; queued duplicates are collapsed before dispatch.
#[derive(Debug, PartialEq, Eq)]
enum CoalesceKey {
    Gain(String),
    Pan(String),
    Effect(String, String),
    MidiBinding(String),
    MidiDeadband,
}

fn coalesce_key(cmd: &UiCommand) -> Option<CoalesceKey> {
    if let UiCommand::SetGain { target, .. } = cmd {
        Some(CoalesceKey::Gain(target.clone()))
    } else if let UiCommand::SetPan { target, .. } = cmd {
        Some(CoalesceKey::Pan(target.clone()))
    } else if let UiCommand::UpdateEffect {
        target, slot_id, ..
    } = cmd
    {
        Some(CoalesceKey::Effect(target.clone(), slot_id.clone()))
    } else if let UiCommand::UpdateMidiBinding(binding) = cmd {
        Some(CoalesceKey::MidiBinding(binding.id.clone()))
    } else if let UiCommand::SetMidiDeadband(_) = cmd {
        Some(CoalesceKey::MidiDeadband)
    } else {
        None
    }
}

async fn run_telemetry_loop(
    telemetry_socket: PathBuf,
    mut fft_rx: watch::Receiver<Option<NodeId>>,
    mailbox: Arc<Mutex<BridgeMailbox>>,
) {
    loop {
        let fft_node_id = *fft_rx.borrow_and_update();
        let sub = TelemetrySubscribe {
            fps: TELEMETRY_FPS,
            fft_node_id,
        };
        let Ok(mut client) = TelemetryClient::connect(&telemetry_socket, sub).await else {
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        };

        loop {
            tokio::select! {
                changed = fft_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                frame = client.next_frame() => {
                    if let Ok(f) = frame {
                        if let Ok(mut guard) = mailbox.lock() {
                            guard.latest_telemetry = Some(f);
                            guard.wake();
                        }
                    } else {
                        tokio::time::sleep(RECONNECT_DELAY).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn fetch_and_push_snapshot(
    client: &KlangClient,
    daemon_version: &str,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<(), ClientError> {
    let snap = client.snapshot().await?;
    let history = client.history().await.unwrap_or_default();
    let ports = client
        .list_ports(&ListPortsParams::default())
        .await
        .unwrap_or_default();
    let midi = client.midi_state().await.ok();
    let settings = client.get_config().await.ok();
    push_snapshot(
        mailbox,
        SnapshotBundle {
            version: daemon_version.to_owned(),
            snapshot: Box::new(snap),
            history,
            ports,
            midi,
            settings,
        },
    );
    Ok(())
}

/// Applies a `midi` or `services` event by fetching the current `midi.state`.
///
/// When no MIDI service is registered on `klangd` (`METHOD_NOT_FOUND` or `SERVICE_UNAVAILABLE`),
/// resets the UI to `MidiState::default()` (`available = false`) without dropping the connection.
async fn refresh_midi(
    client: &KlangClient,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<(), ClientError> {
    match client.midi_state().await {
        Ok(midi) => {
            push_midi(mailbox, midi);
            Ok(())
        }
        Err(ClientError::Rpc(err))
            if err.code == klang_protocol::RpcErrorCode::METHOD_NOT_FOUND
                || err.code == klang_protocol::RpcErrorCode::SERVICE_UNAVAILABLE
                || err.code == klang_protocol::RpcErrorCode::SERVICE_TIMEOUT =>
        {
            push_midi(mailbox, MidiState::default());
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn push_midi(mailbox: &Arc<Mutex<BridgeMailbox>>, midi: MidiState) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_midi = Some(midi);
        guard.wake();
    }
}

fn push_settings(mailbox: &Arc<Mutex<BridgeMailbox>>, settings: GlobalSettings) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_settings = Some(settings);
        guard.wake();
    }
}

fn push_snapshot(mailbox: &Arc<Mutex<BridgeMailbox>>, bundle: SnapshotBundle) {
    if let Ok(mut guard) = mailbox.lock() {
        // The bridge fetches and dispatches on one task, so this bundle's MIDI state and
        // settings are newer than any pushed before it.
        guard.latest_midi = None;
        guard.latest_settings = None;
        guard.latest_snapshot = Some(bundle);
        guard.disconnected = false;
        guard.wake();
    }
}

fn push_disconnected(mailbox: &Arc<Mutex<BridgeMailbox>>) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_snapshot = None;
        guard.latest_telemetry = None;
        guard.latest_midi = None;
        guard.latest_settings = None;
        guard.plugin_scan = None;
        guard.plugin_params.clear();
        guard.transfers.clear();
        guard.connection_gen = guard.connection_gen.wrapping_add(1);
        guard.scan_gen = guard.scan_gen.wrapping_add(1);
        guard.disconnected = true;
        guard.wake();
    }
}

fn push_error(mailbox: &Arc<Mutex<BridgeMailbox>>, err: String) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.last_error = Some(err);
        guard.wake();
    }
}

#[expect(clippy::too_many_lines, reason = "one flat arm per UI command")]
async fn dispatch_command(
    client: &KlangClient,
    cmd: UiCommand,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<(), ClientError> {
    // MIDI mutations answer with the complete new MIDI state; show it right away.
    let midi =
        |result: Result<MidiState, ClientError>| result.map(|state| push_midi(mailbox, state));
    match cmd {
        UiCommand::SetGain { target, gain_db } => {
            let db = Decibels::new(gain_db)?;
            client
                .set_gain(&SetGainParams {
                    target,
                    gain_db: db,
                })
                .await
        }
        UiCommand::RenameVirtual { id, label } => client
            .update_virtual(&UpdateVirtualParams {
                id,
                label: Some(label),
                color: None,
                position: None,
            })
            .await
            .map(|_| ()),
        UiCommand::SetPan { target, pan } => {
            let pan = Pan::new(pan)?;
            client.set_pan(&SetPanParams { target, pan }).await
        }
        UiCommand::UpdateEffect {
            target,
            slot_id,
            effect,
        } => client
            .update_effect(&UpdateEffectParams {
                target,
                slot_id,
                effect,
            })
            .await
            .map(|_| ()),
        UiCommand::ReorderEffects { target, slot_ids } => {
            client
                .reorder_effects(&ReorderEffectsParams { target, slot_ids })
                .await
        }
        UiCommand::AssignApp { app_node, target } => {
            client
                .assign_app(&AssignAppParams {
                    app_node_id: app_node,
                    target,
                    remember: false,
                })
                .await
        }
        UiCommand::UnlinkLink(link_id) => client.unlink(&UnlinkParams::ById { link_id }).await,
        UiCommand::RemoveRule { id } => client.remove_rule(&RemoveRuleParams { id }).await,
        UiCommand::ToggleMute { target } => {
            client
                .set_mute(&ToggleTargetParams {
                    target,
                    action: ToggleAction::Toggle,
                })
                .await
        }
        UiCommand::ToggleSolo { target } => {
            client
                .set_solo(&ToggleTargetParams {
                    target,
                    action: ToggleAction::Toggle,
                })
                .await
        }
        UiCommand::ToggleMono { target } => {
            client
                .set_mono(&ToggleTargetParams {
                    target,
                    action: ToggleAction::Toggle,
                })
                .await
        }
        UiCommand::CreateVirtual { id, label, kind } => client
            .create_virtual(&CreateVirtualParams {
                id,
                label,
                kind,
                channels: 2,
                color: None,
                dsp: Vec::new(),
            })
            .await
            .map(|_| ()),
        UiCommand::DeleteVirtual { id } => client.delete_virtual(&DeleteVirtualParams { id }).await,
        UiCommand::AddEffect {
            target,
            effect,
            index,
        } => client
            .add_effect(&AddEffectParams {
                target,
                effect,
                index,
            })
            .await
            .map(|_| ()),
        UiCommand::ToggleEffectBypass { target, slot_id } => {
            client
                .set_bypass(&SetBypassParams {
                    target,
                    slot_id: Some(slot_id),
                    action: ToggleAction::Toggle,
                })
                .await
        }
        UiCommand::RemoveEffect { target, slot_id } => {
            client
                .remove_effect(&RemoveEffectParams { target, slot_id })
                .await
        }
        UiCommand::LinkNodes {
            output_node,
            input_node,
        } => client
            .link(&LinkParams {
                output_node,
                input_node,
                port_pairs: Vec::new(),
            })
            .await
            .map(|_| ()),
        UiCommand::UnlinkNodes {
            output_node,
            input_node,
        } => {
            client
                .unlink(&UnlinkParams::ByNodes {
                    output_node,
                    input_node,
                })
                .await
        }
        UiCommand::LoadProfile { name } => client.load_profile(&ProfileNameParams { name }).await,
        UiCommand::SaveProfile { name } => client.save_profile(&ProfileNameParams { name }).await,
        UiCommand::SetAutoSave(auto_save) => {
            let params = UpdateGlobalSettingsParams {
                auto_save: Some(auto_save),
                ..UpdateGlobalSettingsParams::default()
            };
            match client.update_config(&params).await {
                Ok(settings) => {
                    push_settings(mailbox, settings);
                    Ok(())
                }
                Err(err) => {
                    // Undo the optimistic switch flip with what `klangd` actually has.
                    if let Ok(settings) = client.get_config().await {
                        push_settings(mailbox, settings);
                    }
                    Err(err)
                }
            }
        }
        UiCommand::Undo => client.undo(&UndoRedoParams { count: 1 }).await.map(|_| ()),
        UiCommand::Redo => client.redo(&UndoRedoParams { count: 1 }).await.map(|_| ()),
        UiCommand::SetMidiPortEnabled { port_id, enabled } => midi(
            client
                .set_midi_port_enabled(&SetMidiPortParams { port_id, enabled })
                .await,
        ),
        UiCommand::AddMidiBinding(params) => {
            client.add_midi_binding(&params).await?;
            midi(client.midi_state().await)
        }
        UiCommand::UpdateMidiBinding(binding) => {
            client.update_midi_binding(&binding).await.map(|_| ())
        }
        UiCommand::RemoveMidiBinding { id } => {
            client
                .remove_midi_binding(&MidiBindingIdParams { id })
                .await
        }
        UiCommand::StartMidiLearn { binding_id, action } => midi(
            client
                .start_midi_learn(&StartMidiLearnParams { binding_id, action })
                .await,
        ),
        UiCommand::CancelMidiLearn => midi(client.cancel_midi_learn().await),
        UiCommand::SetMidiDeadband(ticks) => midi(
            client
                .set_midi_config(&SetMidiConfigParams {
                    idle_deadband: Some(ticks),
                })
                .await,
        ),
        UiCommand::LoadMidiPreset { preset } => midi(
            client
                .load_midi_preset(&LoadMidiPresetParams { preset })
                .await,
        ),
        UiCommand::SaveMidiSurface(surface) => midi(client.save_midi_surface(&surface).await),
        UiCommand::RemoveMidiSurface { id } => midi(
            client
                .remove_midi_surface(&MidiSurfaceIdParams { id })
                .await,
        ),
        UiCommand::StartMidiCapture {
            surface_id,
            control_id,
        } => midi(
            client
                .start_midi_capture(&StartMidiCaptureParams {
                    surface_id,
                    control_id,
                })
                .await,
        ),
        UiCommand::CancelMidiCapture => midi(client.cancel_midi_capture().await),
        UiCommand::AssignMidiControls(assignments) => midi(
            client
                .assign_midi_controls(&AssignMidiControlsParams { assignments })
                .await,
        ),
        // File errors are reported as a toast, not as a lost connection.
        UiCommand::ExportMidiSurface { id, path } => {
            let file = client
                .export_midi_surface(&MidiSurfaceIdParams { id })
                .await?;
            match std::fs::write(&path, file.toml) {
                Ok(()) => push_error(mailbox, format!("Saved {}", path.display())),
                Err(err) => push_error(mailbox, format!("Writing {}: {err}", path.display())),
            }
            Ok(())
        }
        UiCommand::ImportMidiSurface { path } => match std::fs::read_to_string(&path) {
            Ok(toml) => midi(client.import_midi_surface(&MidiSurfaceFile { toml }).await),
            Err(err) => {
                push_error(mailbox, format!("Reading {}: {err}", path.display()));
                Ok(())
            }
        },
        // Plugin queries run in the background: scanning bundles can take seconds, and fader
        // drags queued behind them must not wait.
        UiCommand::ScanPlugins => {
            let client = client.clone();
            let mailbox = Arc::clone(mailbox);
            let (conn_gen, scan_gen) = mailbox.lock().map_or((0, 0), |mut guard| {
                guard.scan_gen = guard.scan_gen.wrapping_add(1);
                guard.plugin_params.clear();
                (guard.connection_gen, guard.scan_gen)
            });
            tokio::spawn(async move {
                let result = client
                    .list_dsp_plugins()
                    .await
                    .map_err(|err| err.to_string());
                if let Ok(mut guard) = mailbox.lock()
                    && guard.connection_gen == conn_gen
                    && guard.scan_gen == scan_gen
                {
                    guard.plugin_scan = Some(result);
                    guard.wake();
                }
            });
            Ok(())
        }
        UiCommand::FetchPluginParams(key) => {
            let client = client.clone();
            let request = DspPluginParamsRequest {
                format: key.format,
                plugin_id: key.id.clone(),
            };
            let mailbox = Arc::clone(mailbox);
            let (conn_gen, scan_gen) = mailbox
                .lock()
                .map_or((0, 0), |guard| (guard.connection_gen, guard.scan_gen));
            tokio::spawn(async move {
                let result = client
                    .dsp_plugin_params(&request)
                    .await
                    .map_err(|err| err.to_string());
                if let Ok(mut guard) = mailbox.lock()
                    && guard.connection_gen == conn_gen
                    && guard.scan_gen == scan_gen
                {
                    guard.plugin_params.push((key, result));
                    guard.wake();
                }
            });
            Ok(())
        }
        // File transfers read or write disk and may reload a profile: run them beside the
        // command loop so fader drags stay live.
        UiCommand::Transfer(cmd) => {
            let client = client.clone();
            let mailbox = Arc::clone(mailbox);
            let conn_gen = mailbox.lock().map_or(0, |guard| guard.connection_gen);
            tokio::spawn(async move {
                let op = cmd.op();
                let result = run_transfer(&client, cmd)
                    .await
                    .unwrap_or_else(|error| TransferResult::Failed { op, error });
                if let Ok(mut guard) = mailbox.lock()
                    && guard.connection_gen == conn_gen
                {
                    guard.transfers.push(result);
                    guard.wake();
                }
            });
            Ok(())
        }
        UiCommand::InspectFft(_) | UiCommand::Refresh => Ok(()),
    }
}

/// Reads or writes the file behind `cmd` and calls `klangd`; errors are user-facing text.
async fn run_transfer(
    client: &KlangClient,
    cmd: TransferCommand,
) -> Result<TransferResult, String> {
    let rpc = |err: ClientError| err.to_string();
    match cmd {
        TransferCommand::ExportSettings { path } => {
            let bundle = client.export_settings().await.map_err(rpc)?;
            write_file(&path, &bundle.toml).await?;
            Ok(TransferResult::SettingsExported { path })
        }
        TransferCommand::ImportSettings { path, mode } => {
            let toml = read_file(&path).await?;
            let result = client
                .import_settings(&SettingsImportParams {
                    toml,
                    mode,
                    reload_active_profile: true,
                })
                .await
                .map_err(rpc)?;
            Ok(TransferResult::SettingsImported(result))
        }
        TransferCommand::ExportProfile { name, path } => {
            let toml = client
                .export_profile(&ProfileNameParams { name: name.clone() })
                .await
                .map_err(rpc)?;
            write_file(&path, &toml).await?;
            Ok(TransferResult::ProfileExported { name, path })
        }
        TransferCommand::ImportProfile { path, name, load } => {
            let toml = read_file(&path).await?;
            let profile = client
                .import_profile(&ImportProfileParams { name, toml, load })
                .await
                .map_err(rpc)?;
            let loaded = load && profile.active;
            Ok(TransferResult::ProfileImported { profile, loaded })
        }
        TransferCommand::CreateProfile(params) => {
            let load = params.load;
            let profile = client.create_profile(&params).await.map_err(rpc)?;
            let loaded = load && profile.active;
            Ok(TransferResult::ProfileCreated { profile, loaded })
        }
        TransferCommand::ImportAutoEq { target, path } => {
            let contents = read_file(&path).await?;
            let slot = client
                .import_autoeq(&ImportAutoEqParams {
                    target: target.clone(),
                    contents,
                })
                .await
                .map_err(rpc)?;
            Ok(TransferResult::AutoEqImported { target, slot })
        }
        TransferCommand::ExportAutoEq { target, path } => {
            let text = client
                .export_autoeq(&TargetNodeParams {
                    target: target.clone(),
                })
                .await
                .map_err(rpc)?;
            write_file(&path, &text).await?;
            Ok(TransferResult::AutoEqExported { target, path })
        }
        TransferCommand::ImportEasyEffectsPreset { target, path, edit } => {
            let contents = read_file(&path).await?;
            let result = client
                .import_easyeffects_preset(&ImportEasyEffectsPresetParams {
                    contents,
                    direction: None,
                    target: Some(target.clone()),
                    save_presets_prefix: None,
                    replace_chain: edit.replaces(),
                })
                .await
                .map_err(rpc)?;
            let file = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            Ok(TransferResult::EasyEffectsPresetImported {
                target,
                file,
                edit,
                result,
            })
        }
        TransferCommand::DiscoverEasyEffects { path } => client
            .discover_easyeffects(&DiscoverEasyEffectsParams { path })
            .await
            .map(TransferResult::EasyEffectsDiscovered)
            .map_err(rpc),
        TransferCommand::MigrateEasyEffects(params) => client
            .migrate_easyeffects(&params)
            .await
            .map(TransferResult::EasyEffectsMigrated)
            .map_err(rpc),
    }
}

/// Largest file the GUI reads for an import (safely below `klang-protocol`'s 4 MiB line limit).
const MAX_IMPORT_BYTES: u64 = 2 * 1024 * 1024;

async fn read_file(path: &Path) -> Result<String, String> {
    let shown = path.display();
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|err| format!("Could not read {shown}: {err}"))?;
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(format!(
            "{shown} is too large to import ({} bytes).",
            meta.len()
        ));
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|err| format!("Could not read {shown}: {err}"))?;
    String::from_utf8(bytes).map_err(|err| format!("{shown} is not a UTF-8 text file: {err}"))
}

async fn write_file(path: &Path, contents: &str) -> Result<(), String> {
    tokio::fs::write(path, contents)
        .await
        .map_err(|err| format!("Could not write {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_snapshot() -> DaemonSnapshot {
        DaemonSnapshot {
            revision: klang_protocol::Revision(1),
            status: klang_protocol::AudioStatus {
                pipewire_connected: true,
                sample_rate: 48_000,
                quantum: 256,
                latency_ms: 5.3,
                xruns: 0,
                dsp_cpu_percent: 0.0,
                active_profile: None,
                revision: klang_protocol::Revision(1),
            },
            nodes: Vec::new(),
            links: Vec::new(),
            virtual_nodes: Vec::new(),
            apps: Vec::new(),
            rules: Vec::new(),
            profiles: Vec::new(),
        }
    }

    #[test]
    fn snapshot_supersedes_older_pushed_midi_state() {
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        push_midi(
            &mailbox,
            MidiState {
                idle_deadband: 1,
                ..MidiState::default()
            },
        );
        push_snapshot(
            &mailbox,
            SnapshotBundle {
                version: "test".to_owned(),
                snapshot: Box::new(empty_snapshot()),
                history: Vec::new(),
                ports: Vec::new(),
                midi: Some(MidiState {
                    idle_deadband: 2,
                    ..MidiState::default()
                }),
                settings: None,
            },
        );
        let mut state = UiState::default();
        let mut guard = mailbox.lock().unwrap();
        assert!(guard.latest_midi.is_none());
        let bundle = guard.latest_snapshot.take().unwrap();
        state.apply_midi(bundle.midi.unwrap_or_default());
        assert_eq!(state.midi.idle_deadband, 2);
    }

    #[test]
    fn snapshot_supersedes_older_config_update_answer() {
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        let settings = GlobalSettings {
            default_profile: "default".to_owned(),
            max_gain_db: 12.0,
            undo_limit: 100,
            telemetry_fps: 60,
            remember_app_routes: true,
            auto_save: true,
        };
        push_settings(&mailbox, settings.clone());
        assert_eq!(
            mailbox.lock().unwrap().latest_settings.as_ref(),
            Some(&settings)
        );
        push_snapshot(
            &mailbox,
            SnapshotBundle {
                version: "test".to_owned(),
                snapshot: Box::new(empty_snapshot()),
                history: Vec::new(),
                ports: Vec::new(),
                midi: None,
                settings: Some(GlobalSettings {
                    auto_save: false,
                    ..settings
                }),
            },
        );
        let mut guard = mailbox.lock().unwrap();
        assert!(guard.latest_settings.is_none());
        let bundle = guard.latest_snapshot.take().unwrap();
        assert_eq!(bundle.settings.map(|s| s.auto_save), Some(false));
    }

    #[test]
    fn push_disconnected_clears_stale_snapshot_and_telemetry() {
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        {
            let mut guard = mailbox.lock().unwrap();
            guard.latest_telemetry = Some(TelemetryFrame {
                seq: 1,
                meters: Vec::new(),
                fft_bins: vec![-20.0; 8],
            });
        }
        push_disconnected(&mailbox);
        let guard = mailbox.lock().unwrap();
        assert!(guard.disconnected);
        assert!(guard.latest_snapshot.is_none());
        assert!(guard.latest_telemetry.is_none());
    }
}
