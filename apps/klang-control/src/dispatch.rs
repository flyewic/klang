//! Control action dispatcher talking to `klangd` over `control.sock` (`ClientSource::Control`).

use std::path::PathBuf;
use std::time::Duration;

use klang_client::{ClientConfig, ClientError, KlangClient};
use klang_protocol::{
    ClientSource, Decibels, ProfileNameParams, SetGainParams, ToggleAction, ToggleTargetParams,
    UndoRedoParams,
};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;
use tracing::{debug, info, warn};

const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// Normalized control action produced by OSC or hotkey bridges.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ControlAction {
    /// Set gain in dB on `target`.
    SetGain { target: String, gain_db: f32 },
    /// Enable, disable, or toggle mute on `target`.
    SetMute {
        target: String,
        action: ToggleAction,
    },
    /// Enable, disable, or toggle solo on `target`.
    SetSolo {
        target: String,
        action: ToggleAction,
    },
    /// Enable, disable, or toggle mono sum on `target`.
    SetMono {
        target: String,
        action: ToggleAction,
    },
    /// Load named profile.
    LoadProfile { name: String },
    /// Undo last transaction.
    Undo,
    /// Redo last undone transaction.
    Redo,
}

/// Connects to `klangd` with auto-reconnect and dispatches incoming [`ControlAction`]s.
pub(crate) async fn run_dispatcher(
    socket_path: PathBuf,
    mut action_rx: mpsc::Receiver<ControlAction>,
) {
    loop {
        let cfg = ClientConfig::new(
            format!("klang-control/{}", env!("CARGO_PKG_VERSION")),
            ClientSource::Control,
        )
        .with_socket_path(socket_path.clone());

        let client = match KlangClient::connect(cfg).await {
            Ok(c) => {
                info!(socket = %socket_path.display(), "connected to klangd control socket");
                c
            }
            Err(err) => {
                debug!(error = %err, "waiting for klangd control socket");
                loop {
                    match action_rx.try_recv() {
                        Ok(_) => {}
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
                tokio::time::sleep(RECONNECT_DELAY).await;
                continue;
            }
        };

        while let Some(action) = action_rx.recv().await {
            match send_action(&client, action).await {
                Ok(()) => {}
                Err(ClientError::Rpc(rpc_err)) => {
                    warn!(
                        code = ?rpc_err.code,
                        msg = %rpc_err.message,
                        "control action rejected by klangd"
                    );
                }
                Err(err) => {
                    warn!(error = %err, "klang-control transport failed; reconnecting");
                    break;
                }
            }
        }
        if action_rx.is_closed() {
            return;
        }

        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

pub(crate) async fn send_action(
    client: &KlangClient,
    action: ControlAction,
) -> Result<(), ClientError> {
    match action {
        ControlAction::SetGain { target, gain_db } => {
            let db = Decibels::new(gain_db)?;
            client
                .set_gain(&SetGainParams {
                    target,
                    gain_db: db,
                })
                .await
        }
        ControlAction::SetMute { target, action } => {
            client
                .set_mute(&ToggleTargetParams { target, action })
                .await
        }
        ControlAction::SetSolo { target, action } => {
            client
                .set_solo(&ToggleTargetParams { target, action })
                .await
        }
        ControlAction::SetMono { target, action } => {
            client
                .set_mono(&ToggleTargetParams { target, action })
                .await
        }
        ControlAction::LoadProfile { name } => {
            client.load_profile(&ProfileNameParams { name }).await
        }
        ControlAction::Undo => client.undo(&UndoRedoParams { count: 1 }).await.map(|_| ()),
        ControlAction::Redo => client.redo(&UndoRedoParams { count: 1 }).await.map(|_| ()),
    }
}
