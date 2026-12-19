//! Async background bridge connecting `klang-gui` to `klangd`'s `control.sock` and
//! `telemetry.sock` over `klang-client` without blocking the CPUI render thread.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpui::Waker;
use klang_client::{ClientConfig, ClientError, KlangClient, TelemetryClient};
use klang_protocol::{
    AddEffectParams, AddRuleParams, AssignAppParams, AssignMidiControlsParams, ClientSource,
    CreateVirtualParams, DaemonInfo, DaemonSnapshot, Decibels, DeleteVirtualParams,
    DiscoverEasyEffectsParams, DspPluginInfo, DspPluginParamInfo, DspPluginParamsRequest,
    EventNotification, EventTopic, GlobalSettings, HistoryEntry, ImportAutoEqParams,
    ImportEasyEffectsPresetParams, ImportProfileParams, LinkParams, ListPortsParams,
    LoadMidiPresetParams, MidiBindingIdParams, MidiState, MidiSurfaceFile, MidiSurfaceIdParams,
    NodeId, Pan, PortInfo, ProfileNameParams, RemoveEffectParams, RemoveRuleParams,
    ReorderEffectsParams, Revision, SetBypassParams, SetGainParams, SetMidiConfigParams,
    SetMidiPortParams, SetPanParams, SettingsImportParams, StartMidiCaptureParams,
    StartMidiLearnParams, SystemMetrics, TargetNodeParams, TelemetryFrame, TelemetrySubscribe,
    ToggleAction, ToggleTargetParams, UndoRedoParams, UnlinkParams, UpdateEffectParams,
    UpdateGlobalSettingsParams, UpdateVirtualParams,
};
use klang_ui::{PluginKey, TransferCommand, TransferOp, TransferResult, UiCommand, UiState};
use tokio::sync::{broadcast, mpsc as async_mpsc, watch};
use tracing::{debug, warn};

const TELEMETRY_FPS: u8 = 60;
const RECONNECT_DELAY: Duration = Duration::from_millis(750);
/// How often `system.info` is re-read, so a package upgrade under a running engine shows up.
const INFO_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// How often `system.metrics` is polled while Settings is visible.
const METRICS_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Coalesce daemon event bursts before refetching snapshots/routes.
const EVENT_REFRESH_DEBOUNCE: Duration = Duration::from_millis(25);
/// Live MIDI monitor input events arrive at ~60 Hz; refetch less often while they stream.
const MIDI_MONITOR_DEBOUNCE: Duration = Duration::from_millis(100);
/// Largest file the GUI reads for an import (safely below `klang-protocol`'s 4 MiB line limit).
const MAX_IMPORT_BYTES: u64 = 2 * 1024 * 1024;

/// Coalesced latest-only mailbox shared between the background Tokio thread and the UI thread.
///
/// Overwriting `latest_telemetry` and `latest_snapshot` guarantees bounded O(1) memory usage
/// even when the desktop window is minimized or hidden for hours.
/// One coherent daemon state fetch: snapshot plus optional side lists when those changed.
struct SnapshotBundle {
    version: String,
    snapshot: Box<DaemonSnapshot>,
    /// Left `Unchanged` by mixer/DSP refreshes, which cannot alter undo history.
    history: Side<Vec<HistoryEntry>>,
    /// Left `Unchanged` by mixer/DSP refreshes, which cannot alter PipeWire ports.
    ports: Side<Vec<PortInfo>>,
    /// `Set(None)` when `midi.state` is unavailable (e.g. `klang-control` is not running).
    midi: Side<Option<MidiState>>,
    /// `Set(None)` when `klangd` does not answer `config.get` (older daemon).
    settings: Side<Option<GlobalSettings>>,
}

/// A side list a refresh either fetched or left alone.
#[derive(Debug)]
enum Side<T> {
    /// Not fetched; keep what the UI already shows.
    Unchanged,
    /// Fetched value.
    Set(T),
}

impl<T> Side<T> {
    const fn is_set(&self) -> bool {
        matches!(self, Self::Set(_))
    }

    /// `self` if it was fetched, else `older`.
    fn or(self, older: Self) -> Self {
        match self {
            Self::Set(_) => self,
            Self::Unchanged => older,
        }
    }
}

/// Whether a refresh also asks `klang-control` for `midi.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MidiFetch {
    Include,
    Skip,
}

/// A `system.info` answer.
enum InfoAnswer {
    Ready(DaemonInfo),
    /// The daemon predates `system.info`.
    Unsupported,
}

/// Whether `klang-gui` should subscribe to 60 Hz `telemetry.sock` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TelemetryMode {
    /// Active view renders live meters or FFT (Mixer, or Patchbay with DSP drawer open).
    Active,
    /// Static view or window hidden in tray: disconnect telemetry completely.
    Paused,
}

/// Whether `klang-gui` should periodically poll `system.metrics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MetricsPolling {
    /// Settings view is visible: fetch immediately and refresh on a timer.
    Active,
    /// Any other view or window hidden: do not poll.
    Paused,
}

/// A `system.metrics` answer.
enum MetricsAnswer {
    Ready(SystemMetrics),
    /// The daemon predates `system.metrics`.
    Unsupported,
}

#[derive(Default)]
struct BridgeMailbox {
    waker: Option<Waker>,
    latest_snapshot: Option<SnapshotBundle>,
    /// Highest snapshot revision pushed on this connection, kept even after the UI thread drains
    /// `latest_snapshot` so a late refresh cannot roll back to an older revision.
    last_snapshot_revision: Option<Revision>,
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
    /// Latest `system.info` answer.
    latest_info: Option<InfoAnswer>,
    /// Latest `system.metrics` answer.
    latest_metrics: Option<MetricsAnswer>,
    /// `klangd` announced it is restarting (`status` event with `action: "restarting"`).
    engine_restarting: bool,
    /// `system.restart` was refused, with the error text.
    restart_failed: Option<String>,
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
    telemetry_mode_tx: watch::Sender<TelemetryMode>,
    metrics_active_tx: watch::Sender<MetricsPolling>,
    mailbox: Arc<Mutex<BridgeMailbox>>,
}

impl GuiBridge {
    /// Spawns a dedicated background Tokio runtime thread speaking `control.sock` and
    /// `telemetry.sock`.
    pub(crate) fn spawn(control_socket: PathBuf, telemetry_socket: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = async_mpsc::unbounded_channel();
        let (telemetry_mode_tx, telemetry_mode_rx) = watch::channel(TelemetryMode::Active);
        let (metrics_active_tx, metrics_active_rx) = watch::channel(MetricsPolling::Paused);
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
                        telemetry_mode_rx,
                        metrics_active_rx,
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

        Self {
            cmd_tx,
            telemetry_mode_tx,
            metrics_active_tx,
            mailbox,
        }
    }

    /// Enables or pauses the 60 Hz `telemetry.sock` subscription.
    pub(crate) fn set_telemetry_mode(&self, mode: TelemetryMode) {
        self.telemetry_mode_tx.send_if_modified(|cur| {
            if *cur == mode {
                false
            } else {
                *cur = mode;
                true
            }
        });
    }

    /// Enables or disables `system.metrics` polling (active only while Settings is visible).
    pub(crate) fn set_metrics_polling(&self, mode: MetricsPolling) {
        self.metrics_active_tx.send_if_modified(|cur| {
            if *cur == mode {
                false
            } else {
                *cur = mode;
                true
            }
        });
    }

    /// Registers `waker` (once) and applies any coalesced snapshots or telemetry into `state`.
    pub(crate) fn poll_updates(&self, state: &mut UiState, waker: Waker) {
        let Ok(mut guard) = self.mailbox.lock() else {
            return;
        };
        if guard.waker.is_none() {
            guard.waker = Some(waker);
        }
        // Before the connection check, so a restart announced just before the drop is seen as
        // going down rather than still pending.
        if std::mem::take(&mut guard.engine_restarting) {
            state.begin_engine_restart();
        }
        if guard.seen_connection_gen != guard.connection_gen {
            guard.seen_connection_gen = guard.connection_gen;
            state.reset_plugin_cache();
            state.engine_connection_lost();
        }
        if let Some(bundle) = guard.latest_snapshot.take() {
            state.daemon_version = bundle.version;
            state.clear_toast();
            if let Side::Set(history) = bundle.history {
                state.history = history;
            }
            state.apply_snapshot(*bundle.snapshot);
            if let Side::Set(ports) = bundle.ports {
                state.apply_ports(ports);
            }
            if let Side::Set(midi) = bundle.midi {
                state.apply_midi(midi.unwrap_or_default());
            }
            if let Side::Set(settings) = bundle.settings {
                state.settings = settings;
            }
        }
        if let Some(answer) = guard.latest_info.take() {
            state.apply_daemon_info(match answer {
                InfoAnswer::Ready(info) => Some(info),
                InfoAnswer::Unsupported => None,
            });
        }
        if let Some(answer) = guard.latest_metrics.take() {
            state.apply_system_metrics(match answer {
                MetricsAnswer::Ready(metrics) => Some(metrics),
                MetricsAnswer::Unsupported => None,
            });
        }
        if let Some(err) = guard.restart_failed.take() {
            state.engine_restart_failed(&err);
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
            state.engine_connection_lost();
            state.set_toast(if state.engine.restarting() {
                "Restarting engine..."
            } else {
                "Disconnected from klangd, reconnecting..."
            });
        }
        if let Some(err) = guard.last_error.take() {
            state.set_toast(err);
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
    telemetry_mode_rx: watch::Receiver<TelemetryMode>,
    mut metrics_rx: watch::Receiver<MetricsPolling>,
    mailbox: Arc<Mutex<BridgeMailbox>>,
) {
    let (fft_tx, fft_rx) = watch::channel::<Option<NodeId>>(None);

    let telemetry_mailbox = Arc::clone(&mailbox);
    tokio::spawn(run_telemetry_loop(
        telemetry_socket,
        telemetry_mode_rx,
        fft_rx,
        telemetry_mailbox,
    ));

    let mut was_disconnected = false;
    loop {
        // Discard stale offline commands while disconnected, but still honor InspectFft and
        // fail queued file transfers so the UI's pending transfer clears.
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let UiCommand::InspectFft(node_id) = cmd {
                fft_tx.send_replace(node_id);
            } else if let UiCommand::Transfer(transfer) = cmd {
                push_offline_transfer_failure(&mailbox, transfer.op());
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

        if run_connected_session(&client, &mut cmd_rx, &fft_tx, &mut metrics_rx, &mailbox).await {
            return;
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

/// Runs one connected `control.sock` session; returns `true` when the UI command channel closed.
#[expect(
    clippy::too_many_lines,
    reason = "single select loop over commands, coalesced event refreshes, and timers"
)]
async fn run_connected_session(
    client: &KlangClient,
    cmd_rx: &mut async_mpsc::UnboundedReceiver<UiCommand>,
    fft_tx: &watch::Sender<Option<NodeId>>,
    metrics_rx: &mut watch::Receiver<MetricsPolling>,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> bool {
    let daemon_version = client.hello().daemon_version.clone();

    if let Err(err) = client.subscribe(EventTopic::ALL.to_vec()).await {
        warn!(error = %err, "events.subscribe failed; reconnecting");
        push_disconnected(mailbox);
        return false;
    }

    if let Err(err) =
        fetch_and_push_snapshot(client, &daemon_version, mailbox, MidiFetch::Include).await
    {
        warn!(error = %err, "initial system.snapshot failed; reconnecting");
        push_disconnected(mailbox);
        return false;
    }
    if let Err(err) = fetch_and_push_info(client, mailbox).await {
        warn!(error = %err, "initial system.info failed; reconnecting");
        push_disconnected(mailbox);
        return false;
    }
    let mut metrics_polling = *metrics_rx.borrow_and_update();
    let mut metrics_supported = true;
    if metrics_polling == MetricsPolling::Active {
        match fetch_and_push_metrics(client, mailbox).await {
            Ok(supported) => metrics_supported = supported,
            Err(err) => {
                warn!(error = %err, "initial system.metrics failed; reconnecting");
                push_disconnected(mailbox);
                return false;
            }
        }
    }

    let mut events = client.events();
    let mut info_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + INFO_REFRESH_INTERVAL,
        INFO_REFRESH_INTERVAL,
    );
    info_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut metrics_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + METRICS_REFRESH_INTERVAL,
        METRICS_REFRESH_INTERVAL,
    );
    metrics_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (refresh_done_tx, mut refresh_done_rx) =
        async_mpsc::unbounded_channel::<Result<EventRefreshOutput, ClientError>>();
    let mut pending_need = RefreshNeed::default();
    let mut refresh_deadline: Option<tokio::time::Instant> = None;
    let mut refresh_gen: u64 = 0;
    let mut in_flight_refresh: Option<(u64, RefreshNeed)> = None;
    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    return true;
                };
                match handle_client_command(
                    client,
                    &daemon_version,
                    cmd,
                    cmd_rx,
                    fft_tx,
                    mailbox,
                )
                .await
                {
                    CommandOutcome::Continue => {}
                    CommandOutcome::PushedState => {
                        refresh_gen = refresh_gen.wrapping_add(1);
                    }
                    CommandOutcome::RefreshedAll => {
                        refresh_gen = refresh_gen.wrapping_add(1);
                        if let Some((_, need)) = &mut in_flight_refresh {
                            // `refresh_all` already fetched everything this in-flight task was after.
                            *need = RefreshNeed::default();
                        }
                    }
                    CommandOutcome::Disconnect => return false,
                }
            }
            ev = events.recv() => {
                match collect_event_burst(ev, &mut events, mailbox) {
                    EventBurst::Closed => return false,
                    EventBurst::Restarting => {}
                    EventBurst::Refresh(need) => {
                        if !need.is_empty() {
                            pending_need.merge(&need);
                            if in_flight_refresh.is_none() {
                                let candidate =
                                    tokio::time::Instant::now() + pending_need.debounce();
                                refresh_deadline = Some(
                                    refresh_deadline.map_or(candidate, |old| old.min(candidate)),
                                );
                            }
                        }
                    }
                }
            }
            () = tokio::time::sleep_until(
                refresh_deadline.unwrap_or_else(tokio::time::Instant::now),
            ), if refresh_deadline.is_some() && in_flight_refresh.is_none() => {
                refresh_deadline = None;
                let need = std::mem::take(&mut pending_need);
                if !need.is_empty() {
                    let started_gen = refresh_gen;
                    in_flight_refresh = Some((started_gen, need.clone()));
                    let refresh_client = client.clone();
                    let refresh_version = daemon_version.clone();
                    let done_tx = refresh_done_tx.clone();
                    tokio::spawn(async move {
                        let result =
                            fetch_event_refresh(&refresh_client, &refresh_version, need).await;
                        drop(done_tx.send(result));
                    });
                }
            }
            maybe_result = refresh_done_rx.recv(), if in_flight_refresh.is_some() => {
                let Some((started_gen, started_need)) = in_flight_refresh.take() else {
                    continue;
                };
                let stale = started_gen != refresh_gen;
                match maybe_result {
                    Some(Ok(
                        EventRefreshOutput::None
                        | EventRefreshOutput::Snapshot(_)
                        | EventRefreshOutput::Midi(_),
                    )) if stale => {
                        pending_need.merge(&started_need);
                    }
                    Some(Ok(EventRefreshOutput::None)) => {}
                    Some(Ok(EventRefreshOutput::Snapshot(bundle))) => {
                        push_snapshot(mailbox, bundle);
                    }
                    Some(Ok(EventRefreshOutput::Midi(midi))) => {
                        push_midi(mailbox, midi);
                    }
                    Some(Err(err)) => {
                        warn!(error = %err, "state refresh after event failed; reconnecting");
                        push_disconnected(mailbox);
                        return false;
                    }
                    None => {
                        warn!("event refresh task ended unexpectedly; reconnecting");
                        push_disconnected(mailbox);
                        return false;
                    }
                }
                if !pending_need.is_empty() {
                    refresh_deadline =
                        Some(tokio::time::Instant::now() + pending_need.debounce());
                }
            }
            _ = info_tick.tick() => {
                if let Err(err) = fetch_and_push_info(client, mailbox).await {
                    warn!(error = %err, "system.info refresh failed; reconnecting");
                    push_disconnected(mailbox);
                    return false;
                }
            }
            changed = metrics_rx.changed() => {
                if changed.is_err() {
                    return true;
                }
                metrics_polling = *metrics_rx.borrow_and_update();
                if metrics_polling == MetricsPolling::Active && metrics_supported {
                    match fetch_and_push_metrics(client, mailbox).await {
                        Ok(supported) => metrics_supported = supported,
                        Err(err) => {
                            warn!(error = %err, "system.metrics fetch failed; reconnecting");
                            push_disconnected(mailbox);
                            return false;
                        }
                    }
                    metrics_tick.reset();
                }
            }
            _ = metrics_tick.tick(), if metrics_supported && metrics_polling == MetricsPolling::Active => {
                match fetch_and_push_metrics(client, mailbox).await {
                    Ok(supported) => metrics_supported = supported,
                    Err(err) => {
                        warn!(error = %err, "system.metrics refresh failed; reconnecting");
                        push_disconnected(mailbox);
                        return false;
                    }
                }
            }
        }
    }
}

/// Which state a burst of daemon events invalidated.
#[derive(Debug, Default, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "coalesces independent dirty flags from event topics"
)]
struct RefreshNeed {
    /// Graph, routing, profile, or status changed: refetch everything.
    full: bool,
    /// Mixer or DSP changed: refetch the snapshot only.
    state: bool,
    /// History changed: refetch the snapshot and history.
    history: bool,
    /// MIDI service state changed.
    midi: bool,
    /// At least one queued event wants prompt handling (anything except live MIDI monitor).
    prompt: bool,
}

impl RefreshNeed {
    fn add_event(&mut self, notif: &EventNotification) {
        let monitor_input = notif.topic == EventTopic::Midi
            && notif.payload.get("action").and_then(|a| a.as_str()) == Some("input");
        if monitor_input {
            self.add_midi_monitor();
        } else {
            self.add_topic(notif.topic);
        }
    }

    fn add_midi_monitor(&mut self) {
        self.midi = true;
    }

    fn add_topic(&mut self, topic: EventTopic) {
        match topic {
            EventTopic::Midi | EventTopic::Services => {
                self.midi = true;
                self.prompt = true;
            }
            EventTopic::Mixer | EventTopic::Dsp => {
                self.state = true;
                self.prompt = true;
            }
            EventTopic::History => {
                self.state = true;
                self.history = true;
                self.prompt = true;
            }
            EventTopic::Graph
            | EventTopic::Virtual
            | EventTopic::Route
            | EventTopic::Profile
            | EventTopic::Status => {
                self.full = true;
                self.prompt = true;
            }
        }
    }

    fn merge(&mut self, other: &Self) {
        self.full |= other.full;
        self.state |= other.state;
        self.history |= other.history;
        self.midi |= other.midi;
        self.prompt |= other.prompt;
    }

    fn is_empty(&self) -> bool {
        !(self.full || self.state || self.history || self.midi)
    }

    const fn midi_fetch(&self) -> MidiFetch {
        if self.midi {
            MidiFetch::Include
        } else {
            MidiFetch::Skip
        }
    }

    fn debounce(&self) -> Duration {
        if self.prompt || self.full || self.state || self.history {
            EVENT_REFRESH_DEBOUNCE
        } else {
            MIDI_MONITOR_DEBOUNCE
        }
    }

    fn everything(&mut self) {
        self.full = true;
        self.midi = true;
        self.history = true;
        self.prompt = true;
    }
}

#[derive(Debug)]
enum EventBurst {
    Refresh(RefreshNeed),
    Restarting,
    Closed,
}

/// Drains the first event plus everything already queued in its burst, coalescing topics.
fn collect_event_burst(
    first: Result<EventNotification, broadcast::error::RecvError>,
    events: &mut broadcast::Receiver<EventNotification>,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> EventBurst {
    let mut need = RefreshNeed::default();
    match first {
        Ok(notif) if is_restarting_event(&notif) => {
            push_engine_restarting(mailbox);
            return EventBurst::Restarting;
        }
        Ok(notif) => need.add_event(&notif),
        Err(broadcast::error::RecvError::Lagged(_)) => need.everything(),
        Err(broadcast::error::RecvError::Closed) => {
            push_disconnected(mailbox);
            return EventBurst::Closed;
        }
    }
    loop {
        match events.try_recv() {
            Ok(next) => {
                note_restarting(&next, mailbox);
                need.add_event(&next);
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) => need.everything(),
            Err(broadcast::error::TryRecvError::Empty) => return EventBurst::Refresh(need),
            Err(broadcast::error::TryRecvError::Closed) => {
                push_disconnected(mailbox);
                return EventBurst::Closed;
            }
        }
    }
}

enum EventRefreshOutput {
    None,
    Snapshot(SnapshotBundle),
    Midi(MidiState),
}

async fn fetch_event_refresh(
    client: &KlangClient,
    daemon_version: &str,
    need: RefreshNeed,
) -> Result<EventRefreshOutput, ClientError> {
    if need.full {
        let bundle = fetch_bundle(
            client,
            daemon_version,
            SnapshotScope::Full,
            HistoryFetch::Include,
            need.midi_fetch(),
        )
        .await?;
        Ok(EventRefreshOutput::Snapshot(bundle))
    } else if need.state {
        let history = if need.history {
            HistoryFetch::Include
        } else {
            HistoryFetch::Skip
        };
        let bundle = fetch_bundle(
            client,
            daemon_version,
            SnapshotScope::State,
            history,
            need.midi_fetch(),
        )
        .await?;
        Ok(EventRefreshOutput::Snapshot(bundle))
    } else if need.midi {
        let midi = fetch_midi_state(client).await?;
        Ok(EventRefreshOutput::Midi(midi.unwrap_or_default()))
    } else {
        Ok(EventRefreshOutput::None)
    }
}

enum CommandOutcome {
    /// Command(s) handled without pushing MIDI, settings, or a full refresh.
    Continue,
    /// Command(s) pushed newer MIDI or settings state.
    PushedState,
    /// Explicit `Refresh` completed, superseding any in-flight event refresh.
    RefreshedAll,
    /// Transport lost; reconnect.
    Disconnect,
}

async fn handle_client_command(
    client: &KlangClient,
    daemon_version: &str,
    mut cmd: UiCommand,
    cmd_rx: &mut async_mpsc::UnboundedReceiver<UiCommand>,
    fft_tx: &watch::Sender<Option<NodeId>>,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> CommandOutcome {
    let mut pushed_state = false;
    if let Some(key) = coalesce_key(&cmd) {
        while let Ok(next) = cmd_rx.try_recv() {
            if coalesce_key(&next).as_ref() == Some(&key) {
                cmd = next;
            } else if let UiCommand::InspectFft(node_id) = next {
                fft_tx.send_replace(node_id);
            } else {
                let touches_midi = command_touches_midi(&cmd);
                let updates_mailbox = command_pushes_state(&cmd);
                if let Err(err) = dispatch_command(client, cmd, mailbox).await {
                    if !report_command_error(mailbox, &err) {
                        return CommandOutcome::Disconnect;
                    }
                    if touches_midi && !refresh_midi_after_command_error(client, mailbox).await {
                        return CommandOutcome::Disconnect;
                    }
                }
                pushed_state |= updates_mailbox;
                cmd = next;
                break;
            }
        }
    }
    if let UiCommand::InspectFft(node_id) = cmd {
        fft_tx.send_replace(node_id);
        return if pushed_state {
            CommandOutcome::PushedState
        } else {
            CommandOutcome::Continue
        };
    }
    let force_refresh = matches!(cmd, UiCommand::Refresh);
    let touches_midi = command_touches_midi(&cmd);
    let updates_mailbox = command_pushes_state(&cmd);
    if let Err(err) = dispatch_command(client, cmd, mailbox).await {
        if !report_command_error(mailbox, &err) {
            return CommandOutcome::Disconnect;
        }
        if touches_midi && !refresh_midi_after_command_error(client, mailbox).await {
            return CommandOutcome::Disconnect;
        }
        pushed_state |= updates_mailbox;
    } else if force_refresh {
        if let Err(err) = refresh_all(client, daemon_version, mailbox).await {
            warn!(error = %err, "snapshot refresh failed; reconnecting");
            push_disconnected(mailbox);
            return CommandOutcome::Disconnect;
        }
        return CommandOutcome::RefreshedAll;
    } else {
        pushed_state |= updates_mailbox;
    }
    if pushed_state {
        CommandOutcome::PushedState
    } else {
        CommandOutcome::Continue
    }
}

/// Commands that push newer `midi` or `settings` state directly into the mailbox.
fn command_pushes_state(cmd: &UiCommand) -> bool {
    command_touches_midi(cmd) || matches!(cmd, UiCommand::SetAutoSave(_))
}

/// Commands whose UI-side optimistic mutation of `midi` must be rolled back by refetching
/// `midi.state` when the RPC is rejected.
fn command_touches_midi(cmd: &UiCommand) -> bool {
    matches!(
        cmd,
        UiCommand::SetMidiPortEnabled { .. }
            | UiCommand::AddMidiBinding(_)
            | UiCommand::UpdateMidiBinding(_)
            | UiCommand::RemoveMidiBinding { .. }
            | UiCommand::StartMidiLearn { .. }
            | UiCommand::CancelMidiLearn
            | UiCommand::SetMidiDeadband(_)
            | UiCommand::LoadMidiPreset { .. }
            | UiCommand::SaveMidiSurface(_)
            | UiCommand::RemoveMidiSurface { .. }
            | UiCommand::StartMidiCapture { .. }
            | UiCommand::CancelMidiCapture
            | UiCommand::AssignMidiControls(_)
            | UiCommand::ImportMidiSurface { .. }
    )
}

/// Reports a failed command. Returns `false` when the transport must be rebuilt.
fn report_command_error(mailbox: &Arc<Mutex<BridgeMailbox>>, err: &ClientError) -> bool {
    if !matches!(err, ClientError::Rpc(_) | ClientError::Protocol(_)) {
        warn!(error = %err, "GUI bridge transport lost; reconnecting");
        push_disconnected(mailbox);
        return false;
    }
    warn!(error = %err, "GUI command failed");
    push_error(mailbox, err.to_string());
    true
}

/// Refetches authoritative `midi.state` after an optimistic MIDI mutation was rejected.
/// Returns `false` when the transport must be rebuilt.
async fn refresh_midi_after_command_error(
    client: &KlangClient,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> bool {
    match refresh_midi(client, mailbox).await {
        Ok(()) => true,
        Err(refresh_err)
            if matches!(refresh_err, ClientError::Rpc(_) | ClientError::Protocol(_)) =>
        {
            push_error(mailbox, refresh_err.to_string());
            true
        }
        Err(refresh_err) => {
            warn!(error = %refresh_err, "MIDI state refresh failed; reconnecting");
            push_disconnected(mailbox);
            false
        }
    }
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
    mut mode_rx: watch::Receiver<TelemetryMode>,
    mut fft_rx: watch::Receiver<Option<NodeId>>,
    mailbox: Arc<Mutex<BridgeMailbox>>,
) {
    loop {
        if *mode_rx.borrow_and_update() == TelemetryMode::Paused {
            if mode_rx.changed().await.is_err() {
                return;
            }
            continue;
        }
        let fft_node_id = *fft_rx.borrow_and_update();
        let sub = TelemetrySubscribe {
            fps: TELEMETRY_FPS,
            fft_node_id,
        };
        let Ok(mut client) = TelemetryClient::connect(&telemetry_socket, sub).await else {
            tokio::select! {
                () = tokio::time::sleep(RECONNECT_DELAY) => {}
                changed = mode_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
            continue;
        };

        let mut last_pushed: Option<TelemetryFrame> = None;
        loop {
            tokio::select! {
                changed = mode_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                changed = fft_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                frame = client.next_frame() => {
                    if let Ok(f) = frame {
                        if last_pushed
                            .as_ref()
                            .is_some_and(|prev| !telemetry_visually_changed(prev, &f))
                        {
                            continue;
                        }
                        last_pushed = Some(f.clone());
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

/// Returns `true` when `next` differs visibly from `prev` (meters above the `-60 dB` display
/// floor or FFT bins above the `-90 dB` EQ canvas floor changed by at least `0.1 dB`). Returning
/// `false` during silence lets CPUI hit its idle framebuffer release timer.
fn telemetry_visually_changed(prev: &TelemetryFrame, next: &TelemetryFrame) -> bool {
    const METER_FLOOR_DB: f32 = -60.0;
    const FFT_FLOOR_DB: f32 = -90.0;
    const EPS_DB: f32 = 0.1;
    let db_diff = |a: f32, b: f32, floor: f32| (a.max(floor) - b.max(floor)).abs() >= EPS_DB;
    if prev.meters.len() != next.meters.len() || prev.fft_bins.len() != next.fft_bins.len() {
        return true;
    }
    for (a, b) in prev.meters.iter().zip(&next.meters) {
        if a.node_id != b.node_id
            || db_diff(a.peak_l_db, b.peak_l_db, METER_FLOOR_DB)
            || db_diff(a.peak_r_db, b.peak_r_db, METER_FLOOR_DB)
            || db_diff(a.rms_l_db, b.rms_l_db, METER_FLOOR_DB)
            || db_diff(a.rms_r_db, b.rms_r_db, METER_FLOOR_DB)
            || (a.gr_db - b.gr_db).abs() >= EPS_DB
        {
            return true;
        }
    }
    prev.fft_bins
        .iter()
        .zip(&next.fft_bins)
        .any(|(&a, &b)| db_diff(a, b, FFT_FLOOR_DB))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotScope {
    Full,
    State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryFetch {
    Include,
    Skip,
}

async fn fetch_bundle(
    client: &KlangClient,
    daemon_version: &str,
    scope: SnapshotScope,
    history_fetch: HistoryFetch,
    midi_fetch: MidiFetch,
) -> Result<SnapshotBundle, ClientError> {
    let full = scope == SnapshotScope::Full;
    let include_history = history_fetch == HistoryFetch::Include;
    let ports_params = ListPortsParams::default();
    let (snap, history, ports, midi, settings) = tokio::join!(
        client.snapshot(),
        async {
            if include_history {
                Side::Set(client.history().await.unwrap_or_default())
            } else {
                Side::Unchanged
            }
        },
        async {
            if full {
                Side::Set(client.list_ports(&ports_params).await.unwrap_or_default())
            } else {
                Side::Unchanged
            }
        },
        async {
            match midi_fetch {
                MidiFetch::Include => Side::Set(fetch_midi_state(client).await.ok().flatten()),
                MidiFetch::Skip => Side::Unchanged,
            }
        },
        async {
            if full {
                Side::Set(client.get_config().await.ok())
            } else {
                Side::Unchanged
            }
        },
    );
    let snap = snap?;
    Ok(SnapshotBundle {
        version: daemon_version.to_owned(),
        snapshot: Box::new(snap),
        history,
        ports,
        midi,
        settings,
    })
}

async fn fetch_and_push_bundle(
    client: &KlangClient,
    daemon_version: &str,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
    scope: SnapshotScope,
    history_fetch: HistoryFetch,
    midi_fetch: MidiFetch,
) -> Result<(), ClientError> {
    let bundle = fetch_bundle(client, daemon_version, scope, history_fetch, midi_fetch).await?;
    push_snapshot(mailbox, bundle);
    Ok(())
}

async fn fetch_and_push_snapshot(
    client: &KlangClient,
    daemon_version: &str,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
    midi_fetch: MidiFetch,
) -> Result<(), ClientError> {
    fetch_and_push_bundle(
        client,
        daemon_version,
        mailbox,
        SnapshotScope::Full,
        HistoryFetch::Include,
        midi_fetch,
    )
    .await
}

fn midi_rpc_unavailable(err: &klang_protocol::RpcError) -> bool {
    err.code == klang_protocol::RpcErrorCode::METHOD_NOT_FOUND
        || err.code == klang_protocol::RpcErrorCode::SERVICE_UNAVAILABLE
        || err.code == klang_protocol::RpcErrorCode::SERVICE_TIMEOUT
}

/// Fetches `midi.state`; an unregistered `klang-control` service maps to `Ok(None)`.
async fn fetch_midi_state(client: &KlangClient) -> Result<Option<MidiState>, ClientError> {
    match client.midi_state().await {
        Ok(midi) => Ok(Some(midi)),
        Err(ClientError::Rpc(err)) if midi_rpc_unavailable(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Applies a `midi` or `services` event by fetching the current `midi.state`.
///
/// When no MIDI service is registered on `klangd` (`METHOD_NOT_FOUND`, `SERVICE_UNAVAILABLE`,
/// or `SERVICE_TIMEOUT`), resets the UI to `MidiState::default()` (`available = false`)
/// without dropping the connection.
async fn refresh_midi(
    client: &KlangClient,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<(), ClientError> {
    let midi = fetch_midi_state(client).await?;
    push_midi(mailbox, midi.unwrap_or_default());
    Ok(())
}

/// Snapshot plus `system.info`, for an explicit refresh.
async fn refresh_all(
    client: &KlangClient,
    daemon_version: &str,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<(), ClientError> {
    fetch_and_push_snapshot(client, daemon_version, mailbox, MidiFetch::Include).await?;
    fetch_and_push_info(client, mailbox).await
}

#[derive(Debug)]
enum OptionalRpc<T> {
    Answer(T),
    Unsupported,
    Ignored,
}

async fn fetch_optional_rpc<T, F>(
    future: F,
    what: &'static str,
) -> Result<OptionalRpc<T>, ClientError>
where
    F: Future<Output = Result<T, ClientError>>,
{
    match future.await {
        Ok(value) => Ok(OptionalRpc::Answer(value)),
        Err(ClientError::Rpc(err))
            if err.code == klang_protocol::RpcErrorCode::METHOD_NOT_FOUND =>
        {
            Ok(OptionalRpc::Unsupported)
        }
        Err(ClientError::Json(err)) => {
            debug!(
                error = %err,
                rpc = what,
                "optional RPC answer did not parse; treating as unsupported"
            );
            Ok(OptionalRpc::Unsupported)
        }
        Err(ClientError::Rpc(err)) => {
            warn!(
                code = err.code.0,
                error = %err.message,
                rpc = what,
                "optional RPC failed"
            );
            Ok(OptionalRpc::Ignored)
        }
        Err(err) => Err(err),
    }
}

/// Reads `system.info`. Daemons that predate it (`METHOD_NOT_FOUND`, or an answer that does not
/// parse) count as "no engine info", which hides the restart banner; other RPC errors keep the
/// last answer. Only transport errors fail.
async fn fetch_and_push_info(
    client: &KlangClient,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<(), ClientError> {
    match fetch_optional_rpc(client.daemon_info(), "system.info").await? {
        OptionalRpc::Answer(info) => push_info(mailbox, InfoAnswer::Ready(info)),
        OptionalRpc::Unsupported => push_info(mailbox, InfoAnswer::Unsupported),
        OptionalRpc::Ignored => {}
    }
    Ok(())
}

fn push_info(mailbox: &Arc<Mutex<BridgeMailbox>>, answer: InfoAnswer) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_info = Some(answer);
        guard.wake();
    }
}

/// Reads `system.metrics`. Returns `Ok(false)` for older daemons (`METHOD_NOT_FOUND` or
/// unparseable answer) so the caller stops polling until the next reconnect.
async fn fetch_and_push_metrics(
    client: &KlangClient,
    mailbox: &Arc<Mutex<BridgeMailbox>>,
) -> Result<bool, ClientError> {
    let (answer, supported) =
        match fetch_optional_rpc(client.system_metrics(), "system.metrics").await? {
            OptionalRpc::Answer(metrics) => (Some(MetricsAnswer::Ready(metrics)), true),
            OptionalRpc::Unsupported => (Some(MetricsAnswer::Unsupported), false),
            OptionalRpc::Ignored => (None, true),
        };
    if let Some(answer) = answer
        && let Ok(mut guard) = mailbox.lock()
    {
        guard.latest_metrics = Some(answer);
        guard.wake();
    }
    Ok(supported)
}

/// Whether `ev` is `klangd` announcing a `system.restart`.
fn is_restarting_event(ev: &EventNotification) -> bool {
    ev.topic == EventTopic::Status
        && ev.payload.get("action").and_then(|a| a.as_str()) == Some("restarting")
}

fn note_restarting(ev: &EventNotification, mailbox: &Arc<Mutex<BridgeMailbox>>) {
    if is_restarting_event(ev) {
        push_engine_restarting(mailbox);
    }
}

fn push_engine_restarting(mailbox: &Arc<Mutex<BridgeMailbox>>) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.engine_restarting = true;
        guard.wake();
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

fn push_snapshot(mailbox: &Arc<Mutex<BridgeMailbox>>, mut bundle: SnapshotBundle) {
    if let Ok(mut guard) = mailbox.lock() {
        if guard
            .last_snapshot_revision
            .is_some_and(|rev| bundle.snapshot.revision < rev)
        {
            return;
        }
        if let Some(prev) = guard.latest_snapshot.take() {
            bundle.history = bundle.history.or(prev.history);
            bundle.ports = bundle.ports.or(prev.ports);
            bundle.midi = bundle.midi.or(prev.midi);
            bundle.settings = bundle.settings.or(prev.settings);
        }
        // The bridge fetches and dispatches on one task, so fields included in this bundle are
        // newer than any pushed before it.
        if bundle.midi.is_set() {
            guard.latest_midi = None;
        }
        if bundle.settings.is_set() {
            guard.latest_settings = None;
        }
        guard.last_snapshot_revision = Some(bundle.snapshot.revision);
        guard.latest_snapshot = Some(bundle);
        guard.disconnected = false;
        guard.wake();
    }
}

fn push_offline_transfer_failure(mailbox: &Arc<Mutex<BridgeMailbox>>, op: TransferOp) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.transfers.push(TransferResult::Failed {
            op,
            error: "Not connected to klangd.".to_owned(),
        });
        guard.wake();
    }
}

fn push_disconnected(mailbox: &Arc<Mutex<BridgeMailbox>>) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_snapshot = None;
        guard.last_snapshot_revision = None;
        guard.latest_telemetry = None;
        guard.latest_midi = None;
        guard.latest_settings = None;
        guard.plugin_scan = None;
        guard.plugin_params.clear();
        guard.transfers.clear();
        guard.latest_info = None;
        guard.latest_metrics = None;
        guard.restart_failed = None;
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
        UiCommand::AddRule {
            match_field,
            pattern,
            target,
        } => client
            .add_rule(&AddRuleParams {
                match_field,
                pattern,
                target,
            })
            .await
            .map(|_| ()),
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
            match write_file(&path, &file.toml).await {
                Ok(()) => push_error(mailbox, format!("Saved {}", path.display())),
                Err(err) => push_error(mailbox, err),
            }
            Ok(())
        }
        UiCommand::ImportMidiSurface { path } => match read_file(&path).await {
            Ok(toml) => midi(client.import_midi_surface(&MidiSurfaceFile { toml }).await),
            Err(err) => {
                push_error(mailbox, err);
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
        // The daemon answers and then drops the connection; run beside the command loop so the
        // drop is noticed by the event stream, not by a command waiting on a dead socket.
        UiCommand::RestartEngine => {
            let client = client.clone();
            let mailbox = Arc::clone(mailbox);
            let conn_gen = mailbox.lock().map_or(0, |guard| guard.connection_gen);
            tokio::spawn(async move {
                match client.restart_daemon().await {
                    Ok(result) => debug!(mode = ?result.mode, "klangd is restarting"),
                    // The socket can close before the answer arrives; the reconnect loop takes
                    // it from here.
                    Err(err @ (ClientError::Disconnected | ClientError::Io(_))) => {
                        debug!(error = %err, "system.restart closed the connection");
                    }
                    Err(ClientError::Rpc(rpc)) => {
                        if let Ok(mut guard) = mailbox.lock()
                            && guard.connection_gen == conn_gen
                        {
                            guard.restart_failed = Some(rpc.message);
                            guard.wake();
                        }
                    }
                    Err(
                        err @ (ClientError::Timeout(_)
                        | ClientError::Protocol(_)
                        | ClientError::Json(_)
                        | ClientError::UnexpectedResponse(_)),
                    ) => {
                        if let Ok(mut guard) = mailbox.lock()
                            && guard.connection_gen == conn_gen
                        {
                            guard.restart_failed = Some(err.to_string());
                            guard.wake();
                        }
                    }
                }
            });
            Ok(())
        }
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

fn read_file_blocking(path: &Path) -> Result<String, String> {
    let shown = path.display();
    #[cfg(target_os = "linux")]
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK prevents opening a FIFO from blocking before fstat verifies it is a regular
        // file, and has no effect on reads from regular files.
        const O_NONBLOCK: i32 = 0o4000;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(path)
    };
    #[cfg(not(target_os = "linux"))]
    let file = std::fs::File::open(path);
    let file = file.map_err(|err| format!("Could not read {shown}: {err}"))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("Could not read {shown}: {err}"))?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a regular file."));
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(format!(
            "{shown} is too large to import ({} bytes).",
            meta.len()
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("Could not read {shown}: {err}"))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_IMPORT_BYTES {
        return Err(format!(
            "{shown} is too large to import ({} bytes).",
            bytes.len()
        ));
    }
    String::from_utf8(bytes).map_err(|err| format!("{shown} is not a UTF-8 text file: {err}"))
}

async fn read_file(path: &Path) -> Result<String, String> {
    let shown = path.display().to_string();
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || read_file_blocking(&path))
        .await
        .map_err(|err| format!("Could not read {shown}: file reader task failed: {err}"))?
}

fn write_file_blocking(path: &Path, contents: &str) -> Result<(), String> {
    std::fs::write(path, contents)
        .map_err(|err| format!("Could not write {}: {err}", path.display()))
}

async fn write_file(path: &Path, contents: &str) -> Result<(), String> {
    let shown = path.display().to_string();
    let path = path.to_path_buf();
    let contents = contents.to_owned();
    tokio::task::spawn_blocking(move || write_file_blocking(&path, &contents))
        .await
        .map_err(|err| format!("Could not write {shown}: writer task failed: {err}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_snapshot() -> DaemonSnapshot {
        DaemonSnapshot {
            revision: Revision(1),
            status: klang_protocol::AudioStatus {
                pipewire_connected: true,
                sample_rate: 48_000,
                quantum: 256,
                latency_ms: 5.3,
                xruns: 0,
                dsp_cpu_percent: 0.0,
                active_profile: None,
                revision: Revision(1),
            },
            nodes: Vec::new(),
            links: Vec::new(),
            virtual_nodes: Vec::new(),
            apps: Vec::new(),
            rules: Vec::new(),
            profiles: Vec::new(),
            default_sink: None,
            default_source: None,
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
                history: Side::Set(Vec::new()),
                ports: Side::Unchanged,
                midi: Side::Set(Some(MidiState {
                    idle_deadband: 2,
                    ..MidiState::default()
                })),
                settings: Side::Unchanged,
            },
        );
        let mut state = UiState::default();
        let mut guard = mailbox.lock().unwrap();
        assert!(guard.latest_midi.is_none());
        let bundle = guard.latest_snapshot.take().unwrap();
        let Side::Set(midi) = bundle.midi else {
            panic!("snapshot dropped its MIDI state");
        };
        state.apply_midi(midi.unwrap_or_default());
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
                history: Side::Set(Vec::new()),
                ports: Side::Unchanged,
                midi: Side::Unchanged,
                settings: Side::Set(Some(GlobalSettings {
                    auto_save: false,
                    ..settings
                })),
            },
        );
        let mut guard = mailbox.lock().unwrap();
        assert!(guard.latest_settings.is_none());
        let bundle = guard.latest_snapshot.take().unwrap();
        assert!(matches!(bundle.settings, Side::Set(Some(ref s)) if !s.auto_save));
    }

    #[test]
    fn light_update_keeps_side_lists_from_unapplied_full_snapshot() {
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        let full = |history, ports, midi| SnapshotBundle {
            version: "test".to_owned(),
            snapshot: Box::new(empty_snapshot()),
            history,
            ports,
            midi,
            settings: Side::Unchanged,
        };
        let saved_history = vec![HistoryEntry {
            revision: Revision(7),
            source: ClientSource::Control,
            label: "Set gain".to_owned(),
            timestamp_ms: 42,
        }];
        push_snapshot(
            &mailbox,
            full(
                Side::Set(saved_history),
                Side::Set(Vec::new()),
                Side::Set(Some(MidiState {
                    idle_deadband: 3,
                    ..MidiState::default()
                })),
            ),
        );
        // A mixer-only refresh lands before the UI thread applied the full one.
        push_snapshot(
            &mailbox,
            full(Side::Unchanged, Side::Unchanged, Side::Unchanged),
        );
        let bundle = mailbox.lock().unwrap().latest_snapshot.take().unwrap();
        assert!(matches!(
            bundle.history,
            Side::Set(ref h)
                if h.len() == 1 && h.first().is_some_and(|e| e.label == "Set gain")
        ));
        assert!(matches!(bundle.ports, Side::Set(ref p) if p.is_empty()));
        assert!(matches!(bundle.midi, Side::Set(Some(ref m)) if m.idle_deadband == 3));
    }

    #[test]
    fn refresh_need_coalesces_topics_and_debounces_live_midi_monitor() {
        let mut monitor_need = RefreshNeed::default();
        monitor_need.add_midi_monitor();
        assert!(monitor_need.midi && !monitor_need.state && !monitor_need.full);
        assert_eq!(monitor_need.debounce(), MIDI_MONITOR_DEBOUNCE);

        monitor_need.add_topic(EventTopic::Midi);
        assert_eq!(monitor_need.debounce(), EVENT_REFRESH_DEBOUNCE);

        let mut history_need = RefreshNeed::default();
        history_need.add_topic(EventTopic::History);
        assert!(history_need.state && history_need.history);
        assert_eq!(history_need.midi_fetch(), MidiFetch::Skip);

        let mut burst = RefreshNeed::default();
        burst.add_topic(EventTopic::Mixer);
        let mut midi_burst = RefreshNeed::default();
        midi_burst.add_midi_monitor();
        burst.merge(&midi_burst);
        assert!(burst.state && burst.midi && !burst.history);
        assert_eq!(burst.midi_fetch(), MidiFetch::Include);
    }

    #[test]
    fn read_file_blocking_rejects_non_regular_oversized_and_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("import.toml");
        std::fs::write(&regular, "name = \"ok\"\n").unwrap();
        assert_eq!(read_file_blocking(&regular).unwrap(), "name = \"ok\"\n");

        let oversized = dir.path().join("huge.toml");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(MAX_IMPORT_BYTES + 1).unwrap();
        let oversized_err = read_file_blocking(&oversized).unwrap_err();
        assert!(oversized_err.contains("too large"), "{oversized_err}");

        let dir_err = read_file_blocking(dir.path()).unwrap_err();
        assert!(dir_err.contains("not a regular file"), "{dir_err}");

        let invalid = dir.path().join("binary.bin");
        std::fs::write(&invalid, [0xff, 0xfe]).unwrap();
        let utf8_err = read_file_blocking(&invalid).unwrap_err();
        assert!(utf8_err.contains("UTF-8"), "{utf8_err}");
    }

    #[test]
    fn write_file_blocking_reports_write_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.toml");
        write_file_blocking(&path, "a = 1\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a = 1\n");
        assert!(write_file_blocking(dir.path(), "x").is_err());
    }

    #[test]
    fn offline_transfer_is_failed_instead_of_dropped() {
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        push_offline_transfer_failure(&mailbox, TransferOp::ImportProfile);
        let guard = mailbox.lock().unwrap();
        assert!(matches!(
            guard.transfers.as_slice(),
            [TransferResult::Failed {
                op: TransferOp::ImportProfile,
                ..
            }]
        ));
    }

    #[test]
    fn midi_commands_request_authoritative_rollback() {
        assert!(command_touches_midi(&UiCommand::SetMidiDeadband(3)));
        assert!(command_touches_midi(&UiCommand::CancelMidiLearn));
        assert!(command_touches_midi(&UiCommand::RemoveMidiSurface {
            id: "s".to_owned(),
        }));
        assert!(!command_touches_midi(&UiCommand::Refresh));
        assert!(!command_touches_midi(&UiCommand::SetGain {
            target: "desktop".to_owned(),
            gain_db: -3.0,
        }));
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
        assert!(guard.last_snapshot_revision.is_none());
        assert!(guard.latest_telemetry.is_none());
    }

    #[test]
    fn push_snapshot_rejects_older_revision_after_drain_until_disconnect() {
        let mailbox = Arc::new(Mutex::new(BridgeMailbox::default()));
        let bundle_at = |rev: u64| {
            let mut snapshot = empty_snapshot();
            snapshot.revision = Revision(rev);
            snapshot.status.revision = Revision(rev);
            SnapshotBundle {
                version: "test".to_owned(),
                snapshot: Box::new(snapshot),
                history: Side::Unchanged,
                ports: Side::Unchanged,
                midi: Side::Unchanged,
                settings: Side::Unchanged,
            }
        };

        push_snapshot(&mailbox, bundle_at(5));
        // Simulate the UI thread draining `latest_snapshot`.
        let drained = mailbox.lock().unwrap().latest_snapshot.take();
        assert_eq!(drained.map(|b| b.snapshot.revision), Some(Revision(5)));

        // An older in-flight snapshot must be rejected even though `latest_snapshot` is empty.
        push_snapshot(&mailbox, bundle_at(4));
        assert!(mailbox.lock().unwrap().latest_snapshot.is_none());

        // Same or newer revision is accepted.
        push_snapshot(&mailbox, bundle_at(5));
        assert_eq!(
            mailbox
                .lock()
                .unwrap()
                .latest_snapshot
                .take()
                .map(|b| b.snapshot.revision),
            Some(Revision(5))
        );

        // Reconnect clears `last_snapshot_revision`, so a new daemon starting at Revision(1) works.
        push_disconnected(&mailbox);
        push_snapshot(&mailbox, bundle_at(1));
        assert_eq!(
            mailbox
                .lock()
                .unwrap()
                .latest_snapshot
                .as_ref()
                .map(|b| b.snapshot.revision),
            Some(Revision(1))
        );
    }
}
