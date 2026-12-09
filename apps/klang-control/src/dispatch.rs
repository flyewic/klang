//! Control action dispatcher talking to `klangd` over `control.sock` (`ClientSource::Control`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use klang_client::{ClientConfig, ClientError, KlangClient};
use klang_protocol::{
    ClientSource, Decibels, EventTopic, ListNodesParams, ProfileNameParams, SetGainParams,
    ToggleAction, ToggleTargetParams, UndoRedoParams,
};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

const RECONNECT_DELAY: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
struct GainCacheInner {
    gains: HashMap<String, f32>,
    external_epoch: u64,
}

/// Shared gain cache and external-mutation epoch for soft-takeover pickup.
#[derive(Debug, Default)]
pub(crate) struct GainCache {
    inner: Mutex<GainCacheInner>,
}

impl GainCache {
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> (u64, HashMap<String, f32>) {
        self.inner.lock().map_or_else(
            |_| (0, HashMap::new()),
            |g| (g.external_epoch, g.gains.clone()),
        )
    }

    pub(crate) fn update_local(&self, target: &str, gain_db: f32) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.gains.insert(target.to_owned(), gain_db);
        }
    }

    pub(crate) fn replace_external(&self, next: HashMap<String, f32>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.gains = next;
            guard.external_epoch = guard.external_epoch.wrapping_add(1);
        }
    }
}

/// Normalized control action produced by MIDI, OSC, or hotkey bridges.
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

/// Connects to `klangd` with auto-reconnect, tracks external gain changes via `events.subscribe`,
/// and dispatches incoming [`ControlAction`]s.
pub(crate) async fn run_dispatcher(
    socket_path: PathBuf,
    mut action_rx: mpsc::Receiver<ControlAction>,
    gain_cache: Arc<GainCache>,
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

        if let Err(err) = client
            .subscribe(vec![EventTopic::Mixer, EventTopic::Profile])
            .await
        {
            warn!(error = %err, "events.subscribe failed; reconnecting");
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        }

        refresh_gains(&client, &gain_cache).await;
        let mut events = client.events();

        loop {
            tokio::select! {
                maybe_action = action_rx.recv() => {
                    let Some(action) = maybe_action else {
                        return;
                    };
                    let gain_update = if let ControlAction::SetGain { ref target, gain_db } = action {
                        Some((target.clone(), gain_db))
                    } else {
                        None
                    };
                    match send_action(&client, action).await {
                        Ok(()) => {
                            if let Some((target, gain_db)) = gain_update {
                                gain_cache.update_local(&target, gain_db);
                            }
                        }
                        Err(ClientError::Rpc(rpc_err)) => {
                            warn!(code = ?rpc_err.code, msg = %rpc_err.message, "control action rejected by klangd");
                        }
                        Err(err) => {
                            warn!(error = %err, "klang-control transport failed; reconnecting");
                            break;
                        }
                    }
                }
                ev = events.recv() => {
                    match ev {
                        Ok(notif) if notif.source != ClientSource::Control => {
                            refresh_gains(&client, &gain_cache).await;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            refresh_gains(&client, &gain_cache).await;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            warn!("klangd control socket closed; reconnecting");
                            break;
                        }
                    }
                }
            }
        }

        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn refresh_gains(client: &KlangClient, gain_cache: &GainCache) {
    let mut map = HashMap::new();
    if let Ok(virtuals) = client.list_virtual().await {
        for v in virtuals {
            map.insert(v.id, v.gain_db.get());
        }
    }
    if let Ok(nodes) = client.list_nodes(&ListNodesParams::default()).await {
        for n in nodes {
            map.insert(n.id.0.to_string(), n.gain_db.get());
        }
    }
    gain_cache.replace_external(map);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_cache_tracks_local_and_external_epochs_atomically() {
        let cache = GainCache::default();
        let (ep0, map0) = cache.snapshot();
        assert_eq!(ep0, 0);
        assert!(map0.is_empty());

        cache.update_local("music", -6.0);
        let (ep1, map1) = cache.snapshot();
        assert_eq!(ep1, 0, "local update must not bump external epoch");
        assert_eq!(map1.get("music"), Some(&-6.0));

        let mut ext = HashMap::new();
        ext.insert("music".to_owned(), -12.0);
        ext.insert("mic".to_owned(), 0.0);
        cache.replace_external(ext);
        let (ep2, map2) = cache.snapshot();
        assert_eq!(ep2, 1);
        assert_eq!(map2.get("music"), Some(&-12.0));
        assert_eq!(map2.get("mic"), Some(&0.0));
    }
}
