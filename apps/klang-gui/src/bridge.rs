//! Async background bridge connecting `klang-gui` to `klangd`'s `control.sock` and
//! `telemetry.sock` over `klang-client` without blocking the CPUI render thread.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpui::Waker;
use klang_client::{ClientConfig, ClientError, KlangClient, TelemetryClient};
use klang_protocol::{
    AddEffectParams, AssignAppParams, ClientSource, CreateVirtualParams, DaemonSnapshot, Decibels,
    DeleteVirtualParams, EventTopic, HistoryEntry, LinkParams, ListPortsParams, NodeId, Pan,
    PortInfo, ProfileNameParams, RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams,
    SetBypassParams, SetGainParams, SetPanParams, TelemetryFrame, TelemetrySubscribe, ToggleAction,
    ToggleTargetParams, UndoRedoParams, UnlinkParams, UpdateEffectParams, UpdateVirtualParams,
};
use klang_ui::{UiCommand, UiState};
use tokio::sync::{mpsc as async_mpsc, watch};
use tracing::{debug, warn};

const TELEMETRY_FPS: u8 = 60;
const RECONNECT_DELAY: Duration = Duration::from_millis(750);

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
}

#[derive(Default)]
struct BridgeMailbox {
    waker: Option<Waker>,
    latest_snapshot: Option<SnapshotBundle>,
    latest_telemetry: Option<TelemetryFrame>,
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
        if let Some(bundle) = guard.latest_snapshot.take() {
            state.daemon_version = bundle.version;
            state.toast = None;
            state.history = bundle.history;
            state.apply_snapshot(*bundle.snapshot);
            state.apply_ports(bundle.ports);
        }
        if let Some(frame) = guard.latest_telemetry.take() {
            state.apply_telemetry(frame);
        }
        if guard.disconnected {
            guard.disconnected = false;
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
                    match ev {
                        Ok(_)
                        | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            while events.try_recv().is_ok() {}
                            if let Err(err) = fetch_and_push_snapshot(&client, &daemon_version, &mailbox).await {
                                warn!(error = %err, "snapshot after event failed; reconnecting");
                                push_disconnected(&mailbox);
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            push_disconnected(&mailbox);
                            break;
                        }
                    }
                }
            }
        }

        tokio::time::sleep(RECONNECT_DELAY).await;
    }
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
                if let Err(err) = dispatch_command(client, cmd).await {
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
    if let Err(err) = dispatch_command(client, cmd).await {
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
    push_snapshot(
        mailbox,
        SnapshotBundle {
            version: daemon_version.to_owned(),
            snapshot: Box::new(snap),
            history,
            ports,
        },
    );
    Ok(())
}

fn push_snapshot(mailbox: &Arc<Mutex<BridgeMailbox>>, bundle: SnapshotBundle) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_snapshot = Some(bundle);
        guard.disconnected = false;
        guard.wake();
    }
}

fn push_disconnected(mailbox: &Arc<Mutex<BridgeMailbox>>) {
    if let Ok(mut guard) = mailbox.lock() {
        guard.latest_snapshot = None;
        guard.latest_telemetry = None;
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
async fn dispatch_command(client: &KlangClient, cmd: UiCommand) -> Result<(), ClientError> {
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
        UiCommand::Undo => client.undo(&UndoRedoParams { count: 1 }).await.map(|_| ()),
        UiCommand::Redo => client.redo(&UndoRedoParams { count: 1 }).await.map(|_| ()),
        UiCommand::InspectFft(_) | UiCommand::Refresh => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
