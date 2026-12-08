//! Tokio NDJSON JSON-RPC 2.0 Unix-domain socket server for `klangd`.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use klang_engine::KlangEngine;
use klang_protocol::{
    ClientSource, EventNotification, EventTopic, HelloParams, MAX_LINE_BYTES, RpcError,
    RpcErrorCode, RpcNotification, RpcRequest, RpcResponse, SubscribeParams, decode_line,
    default_runtime_dir, encode_line, methods::method,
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
/// Ensures the parent directory exists (applying `0700` only to newly created directories or the
/// dedicated Klang runtime directory), refuses startup if another `klangd` is already listening,
/// removes stale socket files before binding, calls [`KlangEngine::shutdown`] on exit, and unlinks
/// the socket.
pub(crate) async fn serve_control_socket(
    socket_path: &Path,
    engine: Arc<Mutex<KlangEngine>>,
    mut shutdown_rx: oneshot::Receiver<()>,
) -> Result<()> {
    prepare_socket_dir(socket_path)?;
    ensure_socket_path_available(socket_path).await?;

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding control socket at {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("setting 0600 permissions on {}", socket_path.display()))?;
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
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);

    let created = !parent.exists();
    if created {
        fs::create_dir_all(&parent)
            .with_context(|| format!("creating runtime dir {}", parent.display()))?;
    }

    if created || parent == default_runtime_dir() {
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting 0700 permissions on {}", parent.display()))?;
    }
    Ok(())
}

async fn ensure_socket_path_available(socket_path: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("inspecting existing path {}", socket_path.display()));
        }
    };

    if !meta.file_type().is_socket() {
        bail!(
            "refusing to remove non-socket path at {}",
            socket_path.display()
        );
    }

    match UnixStream::connect(socket_path).await {
        Ok(_) => {
            bail!(
                "another klangd instance is already listening at {}",
                socket_path.display()
            );
        }
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
            match fs::remove_file(socket_path) {
                Ok(()) => Ok(()),
                Err(rm_err) if rm_err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(rm_err) => Err(rm_err)
                    .with_context(|| format!("removing stale socket at {}", socket_path.display())),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err)
            .with_context(|| format!("probing existing socket at {}", socket_path.display())),
    }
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

    let max_frame_bytes = MAX_LINE_BYTES.saturating_add(1);
    let mut buf = Vec::new();

    loop {
        if buf.len() > MAX_LINE_BYTES {
            let resp = RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::INVALID_REQUEST, "message exceeds 4 MiB limit"),
            );
            drop(write_json_line(&mut write_half, &resp).await);
            break;
        }

        let remaining =
            u64::try_from(max_frame_bytes.saturating_sub(buf.len())).unwrap_or(u64::MAX);
        let mut bounded = (&mut reader).take(remaining);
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
                            drop(write_json_line(&mut write_half, &resp).await);
                            break;
                        }

                        let response = process_line(
                            &buf,
                            &engine,
                            &events_tx,
                            &mut client_source,
                            &mut subscribed,
                        );
                        buf.clear();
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
                    Ok(_) => {}
                    Err(RecvError::Lagged(skipped)) => {
                        if !subscribed.is_empty() {
                            warn!(skipped, "event subscriber lagged behind; closing connection");
                            break;
                        }
                    }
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
    if let Err(err) = req.validate() {
        return RpcResponse::err(
            Some(req.id),
            RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
        );
    }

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
        CreateVirtualParams, Decibels, RequestId, Revision, RpcOutcome, SetGainParams,
        UndoRedoParams, VirtualNodeKind,
    };
    use klang_pw::MockPipeWire;

    use super::*;

    fn test_engine(dir: &Path) -> Arc<Mutex<KlangEngine>> {
        let store = ConfigStore::new(dir.join("config"));
        Arc::new(Mutex::new(KlangEngine::new(
            Box::new(MockPipeWire::seeded_desktop()),
            store,
        )))
    }

    async fn wait_for_socket(sock: &Path) {
        for _ in 0..50 {
            if UnixStream::connect(sock).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("control socket {} did not become reachable", sock.display());
    }

    #[tokio::test]
    async fn klangd_serves_klang_client_rpcs_events_and_graceful_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("runtime").join("control.sock");
        let engine = test_engine(dir.path());

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let sock_clone = sock.clone();
        let engine_clone = Arc::clone(&engine);
        let server_task = tokio::spawn(async move {
            serve_control_socket(&sock_clone, engine_clone, shutdown_rx)
                .await
                .unwrap();
        });

        wait_for_socket(&sock).await;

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

    #[test]
    fn prepare_socket_dir_preserves_existing_parent_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();

        // Existing non-klang parent must keep its original permissions.
        prepare_socket_dir(&shared.join("control.sock")).unwrap();
        let mode = fs::metadata(&shared).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        // Newly created subdirectory receives 0700.
        let fresh = dir.path().join("fresh");
        prepare_socket_dir(&fresh.join("control.sock")).unwrap();
        let fresh_mode = fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(fresh_mode, 0o700);
    }

    #[tokio::test]
    async fn serve_control_socket_refuses_active_listener_and_cleans_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("runtime").join("control.sock");

        // Leave a stale socket file on disk from a dropped listener.
        prepare_socket_dir(&sock).unwrap();
        let stale = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        drop(stale);
        assert!(sock.exists());

        // First daemon cleans up the stale socket and starts listening.
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let sock_clone = sock.clone();
        let engine_one = test_engine(dir.path());
        let server_task = tokio::spawn(async move {
            serve_control_socket(&sock_clone, engine_one, shutdown_rx)
                .await
                .unwrap();
        });
        wait_for_socket(&sock).await;

        // Second daemon on the same path must fail without disturbing the first.
        let (_tx2, rx2) = oneshot::channel();
        let second_err = serve_control_socket(&sock, test_engine(dir.path()), rx2)
            .await
            .unwrap_err();
        assert!(
            second_err.to_string().contains("already listening"),
            "unexpected error: {second_err}"
        );

        // First daemon is still reachable.
        let client = KlangClient::connect(
            ClientConfig::new("still-alive", ClientSource::Cli)
                .with_socket_path(&sock)
                .with_timeout(Duration::from_secs(2)),
        )
        .await
        .unwrap();
        let _status = client.status().await.unwrap();
        drop(client);

        shutdown_tx.send(()).unwrap();
        server_task.await.unwrap();
    }

    #[test]
    fn subscription_rejects_invalid_jsonrpc_version() {
        let dir = tempfile::tempdir().unwrap();
        let engine = test_engine(dir.path());
        let (events_tx, _) = broadcast::channel::<EventNotification>(16);
        let mut client_source = ClientSource::Script;
        let mut subscribed = HashSet::new();

        let bad_sub =
            br#"{"jsonrpc":"1.0","id":1,"method":"events.subscribe","params":{"topics":["virtual"]}}"#;
        let sub_resp = process_line(
            bad_sub,
            &engine,
            &events_tx,
            &mut client_source,
            &mut subscribed,
        );
        assert!(matches!(
            sub_resp.outcome,
            RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_REQUEST
        ));
        assert!(subscribed.is_empty());

        subscribed.insert(EventTopic::Virtual);
        let bad_unsub =
            br#"{"jsonrpc":"1.0","id":2,"method":"events.unsubscribe","params":{"topics":["virtual"]}}"#;
        let unsub_resp = process_line(
            bad_unsub,
            &engine,
            &events_tx,
            &mut client_source,
            &mut subscribed,
        );
        assert!(matches!(
            unsub_resp.outcome,
            RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_REQUEST
        ));
        assert!(subscribed.contains(&EventTopic::Virtual));
    }

    #[tokio::test]
    async fn lagged_event_subscriber_is_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let engine = test_engine(dir.path());
        let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
        let (server_stream, client_stream) = UnixStream::pair().unwrap();

        let conn_task = tokio::spawn(handle_connection(server_stream, engine, events_tx.clone()));
        let (client_read, mut client_write) = client_stream.into_split();
        let mut client_reader = BufReader::new(client_read);

        // Subscribe to Virtual events.
        client_write
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"events.subscribe","params":{"topics":["virtual"]}}"#,
            )
            .await
            .unwrap();
        client_write.write_all(b"\n").await.unwrap();
        client_write.flush().await.unwrap();

        let mut line = String::new();
        client_reader.read_line(&mut line).await.unwrap();
        let resp: RpcResponse = decode_line(&line).unwrap();
        assert!(matches!(resp.outcome, RpcOutcome::Result(_)));

        // Overflow the broadcast channel beyond its capacity.
        let overflow_count = u64::try_from(EVENT_BROADCAST_CAPACITY).unwrap() + 16;
        for rev in 1..=overflow_count {
            drop(events_tx.send(EventNotification {
                revision: Revision(rev),
                topic: EventTopic::Virtual,
                source: ClientSource::Cli,
                payload: Value::Null,
            }));
        }

        // The server must detect lag and close the connection.
        tokio::time::timeout(Duration::from_secs(2), conn_task)
            .await
            .unwrap()
            .unwrap();

        // Draining any buffered notifications eventually yields EOF.
        let mut eof = false;
        for _ in 0..=EVENT_BROADCAST_CAPACITY {
            line.clear();
            let n =
                tokio::time::timeout(Duration::from_secs(2), client_reader.read_line(&mut line))
                    .await
                    .unwrap()
                    .unwrap();
            if n == 0 {
                eof = true;
                break;
            }
        }
        assert!(eof, "expected EOF after subscriber lagged");
    }

    #[tokio::test]
    async fn partial_request_bytes_survive_interleaved_event_notification() {
        let dir = tempfile::tempdir().unwrap();
        let engine = test_engine(dir.path());
        let (events_tx, _) = broadcast::channel::<EventNotification>(16);
        let (server_stream, client_stream) = UnixStream::pair().unwrap();

        let conn_task = tokio::spawn(handle_connection(server_stream, engine, events_tx.clone()));
        let (client_read, mut client_write) = client_stream.into_split();
        let mut client_reader = BufReader::new(client_read);

        // Subscribe to Virtual events first.
        client_write
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"events.subscribe\",\"params\":{\"topics\":[\"virtual\"]}}\n",
            )
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        let mut line = String::new();
        client_reader.read_line(&mut line).await.unwrap();
        let sub_resp: RpcResponse = decode_line(&line).unwrap();
        assert!(matches!(sub_resp.outcome, RpcOutcome::Result(_)));

        // Send only the first half of a JSON-RPC request (no trailing newline yet).
        client_write
            .write_all(br#"{"jsonrpc":"2.0","id":2,"#)
            .await
            .unwrap();
        client_write.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Emit an event so the event branch wins select! while read_until holds partial bytes.
        events_tx
            .send(EventNotification {
                revision: Revision(1),
                topic: EventTopic::Virtual,
                source: ClientSource::Cli,
                payload: serde_json::json!({ "action": "test" }),
            })
            .unwrap();

        // Confirm the event notification arrived before sending the second half of the request.
        line.clear();
        tokio::time::timeout(Duration::from_secs(2), client_reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let notif: RpcNotification = decode_line(&line).unwrap();
        assert_eq!(notif.method, method::EVENTS_NOTIFY);

        // Now send the remainder of the request and verify the full request parses cleanly.
        client_write
            .write_all(b"\"method\":\"system.status\"}\n")
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        line.clear();
        tokio::time::timeout(Duration::from_secs(2), client_reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let resp: RpcResponse = decode_line(&line).unwrap();
        assert_eq!(resp.id, Some(RequestId::Number(2)));
        assert!(matches!(resp.outcome, RpcOutcome::Result(_)));

        drop(client_write);
        drop(client_reader);
        tokio::time::timeout(Duration::from_secs(2), conn_task)
            .await
            .unwrap()
            .unwrap();
    }
}
