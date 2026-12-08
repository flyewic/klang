//! Tokio NDJSON JSON-RPC 2.0 Unix-domain socket server for `klangd`.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use klang_engine::KlangEngine;
use klang_protocol::{
    ClientSource, EventNotification, EventTopic, HelloParams, MAX_LINE_BYTES, RpcError,
    RpcErrorCode, RpcNotification, RpcRequest, RpcResponse, SubscribeParams, decode_line,
    encode_line, methods::method,
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, oneshot};
use tracing::{debug, info, warn};

const EVENT_BROADCAST_CAPACITY: usize = 256;

/// Binds `control.sock` and serves clients until `shutdown_rx` resolves.
///
/// Ensures the parent runtime directory exists with `0700` permissions, removes any stale
/// socket file before binding, calls [`KlangEngine::shutdown`] on exit, and unlinks the socket.
pub(crate) async fn serve_control_socket(
    socket_path: &Path,
    engine: Arc<Mutex<KlangEngine>>,
    mut shutdown_rx: oneshot::Receiver<()>,
) -> Result<()> {
    prepare_socket_dir(socket_path)?;
    if socket_path.exists() {
        fs::remove_file(socket_path)
            .with_context(|| format!("removing stale socket at {}", socket_path.display()))?;
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding control socket at {}", socket_path.display()))?;
    info!(path = %socket_path.display(), "klangd control socket listening");

    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                info!("klangd shutting down");
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        let engine_clone = Arc::clone(&engine);
                        let events_clone = events_tx.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, engine_clone, events_clone).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to accept client connection");
                    }
                }
            }
        }
    }

    if let Ok(mut guard) = engine.lock() {
        guard.shutdown();
    }
    if socket_path.exists() {
        drop(fs::remove_file(socket_path));
    }
    Ok(())
}

fn prepare_socket_dir(socket_path: &Path) -> Result<()> {
    let parent = socket_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    fs::create_dir_all(&parent)
        .with_context(|| format!("creating runtime dir {}", parent.display()))?;
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("setting 0700 permissions on {}", parent.display()))?;
    Ok(())
}

async fn handle_connection(
    stream: UnixStream,
    engine: Arc<Mutex<KlangEngine>>,
    events_tx: broadcast::Sender<EventNotification>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut events_rx = events_tx.subscribe();
    let mut subscribed: HashSet<EventTopic> = HashSet::new();
    let mut client_source = ClientSource::Script;

    let max_read = u64::try_from(MAX_LINE_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf = Vec::new();

    loop {
        buf.clear();
        let mut bounded = (&mut reader).take(max_read);
        tokio::select! {
            read_res = bounded.read_until(b'\n', &mut buf) => {
                match read_res {
                    Ok(0) => break,
                    Err(err) => {
                        debug!(error = %err, "client socket read error");
                        break;
                    }
                    Ok(_) => {
                        if buf.len() > MAX_LINE_BYTES {
                            let resp = RpcResponse::err(
                                None,
                                RpcError::new(RpcErrorCode::INVALID_REQUEST, "message exceeds 4 MiB limit"),
                            );
                            if write_json_line(&mut write_half, &resp).await.is_err() {
                                break;
                            }
                            break;
                        }

                        let response = process_line(
                            &buf,
                            &engine,
                            &events_tx,
                            &mut client_source,
                            &mut subscribed,
                        );
                        if write_json_line(&mut write_half, &response).await.is_err() {
                            break;
                        }
                    }
                }
            }
            event_res = events_rx.recv() => {
                match event_res {
                    Ok(event) if subscribed.contains(&event.topic) => {
                        if let Ok(notif) = RpcNotification::new(method::EVENTS_NOTIFY, &event)
                            && write_json_line(&mut write_half, &notif).await.is_err()
                        {
                            break;
                        }
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        }
    }
}

fn process_line(
    buf: &[u8],
    engine: &Arc<Mutex<KlangEngine>>,
    events_tx: &broadcast::Sender<EventNotification>,
    client_source: &mut ClientSource,
    subscribed: &mut HashSet<EventTopic>,
) -> RpcResponse {
    let Ok(line) = std::str::from_utf8(buf) else {
        return RpcResponse::err(
            None,
            RpcError::new(RpcErrorCode::PARSE_ERROR, "invalid UTF-8"),
        );
    };
    let req: RpcRequest = match decode_line(line) {
        Ok(req) => req,
        Err(err) => {
            return RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::PARSE_ERROR, err.to_string()),
            );
        }
    };

    // Handle connection-local subscription methods directly.
    match req.method.as_str() {
        method::EVENTS_SUBSCRIBE => {
            return handle_subscription(&req, subscribed, SubscriptionOp::Subscribe);
        }
        method::EVENTS_UNSUBSCRIBE => {
            return handle_subscription(&req, subscribed, SubscriptionOp::Unsubscribe);
        }
        method::SYSTEM_HELLO => {
            if let Some(params) = &req.params
                && let Ok(hello) = serde_json::from_value::<HelloParams>(params.clone())
            {
                *client_source = hello.source;
            }
        }
        _ => {}
    }

    let outcome = {
        let Ok(mut guard) = engine.lock() else {
            return RpcResponse::err(
                Some(req.id),
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine lock poisoned"),
            );
        };
        guard.handle_request(*client_source, &req)
    };

    for event in outcome.events {
        drop(events_tx.send(event));
    }
    outcome.response
}

#[derive(Clone, Copy)]
enum SubscriptionOp {
    Subscribe,
    Unsubscribe,
}

fn handle_subscription(
    req: &RpcRequest,
    subscribed: &mut HashSet<EventTopic>,
    op: SubscriptionOp,
) -> RpcResponse {
    let params = req.params.clone().unwrap_or(Value::Null);
    let parsed: SubscribeParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(err) => {
            return RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()),
            );
        }
    };
    for topic in parsed.topics {
        match op {
            SubscriptionOp::Subscribe => {
                subscribed.insert(topic);
            }
            SubscriptionOp::Unsubscribe => {
                subscribed.remove(&topic);
            }
        }
    }
    RpcResponse::ok_null(req.id.clone())
}

async fn write_json_line<T: serde::Serialize + Sync>(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    value: &T,
) -> Result<()> {
    let encoded = encode_line(value)?;
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use klang_client::{ClientConfig, KlangClient};
    use klang_config::ConfigStore;
    use klang_protocol::{
        CreateVirtualParams, Decibels, SetGainParams, UndoRedoParams, VirtualNodeKind,
    };
    use klang_pw::MockPipeWire;

    use super::*;

    #[tokio::test]
    async fn klangd_serves_klang_client_rpcs_events_and_graceful_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("runtime").join("control.sock");
        let store = ConfigStore::new(dir.path().join("config"));
        let engine = Arc::new(Mutex::new(KlangEngine::new(
            Box::new(MockPipeWire::seeded_desktop()),
            store,
        )));

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let sock_clone = sock.clone();
        let engine_clone = Arc::clone(&engine);
        let server_task = tokio::spawn(async move {
            serve_control_socket(&sock_clone, engine_clone, shutdown_rx)
                .await
                .unwrap();
        });

        // Wait briefly for the listener to bind.
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(sock.exists());

        let client = KlangClient::connect(
            ClientConfig::new("e2e-test", ClientSource::Cli)
                .with_socket_path(&sock)
                .with_timeout(Duration::from_secs(2)),
        )
        .await
        .unwrap();

        let mut events = client.events();
        client
            .subscribe(vec![EventTopic::Virtual, EventTopic::Mixer])
            .await
            .unwrap();

        let created = client
            .create_virtual(&CreateVirtualParams {
                id: "comms".to_owned(),
                label: "Comms".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: None,
                dsp: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(created.id, "comms");

        let evt = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evt.topic, EventTopic::Virtual);

        client
            .set_gain(&SetGainParams {
                target: "comms".to_owned(),
                gain_db: Decibels::new(-3.0).unwrap(),
            })
            .await
            .unwrap();

        let undone = client.undo(&UndoRedoParams { count: 1 }).await.unwrap();
        assert_eq!(undone.len(), 1);

        drop(client);
        shutdown_tx.send(()).unwrap();
        server_task.await.unwrap();
        assert!(!sock.exists());
    }
}
