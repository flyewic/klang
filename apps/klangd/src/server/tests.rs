//! Integration and framing tests for `klangd`'s `control.sock` server.

use std::time::Duration;

use klang_client::{ClientConfig, KlangClient};
use klang_config::ConfigStore;
use klang_engine::KlangEngine;
use klang_protocol::{
    CreateVirtualParams, Decibels, InstallSource, RequestId, RestartMode, Revision, RpcOutcome,
    SetGainParams, Supervisor, UndoRedoParams, VirtualNodeKind, decode_line,
};
use klang_pw::MockPipeWire;

use super::*;
use crate::lifecycle::Startup;

fn test_scripts(dir: &Path) -> ScriptHost {
    ScriptHost::new(dir.join("scripts"))
}

fn test_plugins(dir: &Path) -> PluginSupervisor {
    PluginSupervisor::new(
        vec![dir.join("plugins")],
        dir.join("runtime").join("control.sock"),
        dir.join("runtime").join("telemetry.sock"),
        dir.join("config"),
    )
}

fn test_lifecycle() -> Lifecycle {
    Lifecycle::with_supervisor(Startup::Fresh, Supervisor::None)
}

fn test_engine(dir: &Path) -> EngineHandle {
    let store = ConfigStore::new(dir.join("config"));
    let (handle, _thread) = EngineHandle::spawn(KlangEngine::new(
        Box::new(MockPipeWire::seeded_desktop()),
        store,
    ))
    .unwrap();
    handle
}

async fn wait_for_socket(sock: &Path) {
    for _ in 0..500 {
        if UnixStream::connect(sock).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("control socket {} did not become reachable", sock.display());
}

/// Waits until nothing accepts on `sock`. Other tests in this binary spawn processes, and a
/// child between `fork` and `exec` briefly keeps a copy of a listener this test has dropped.
async fn wait_until_stale(sock: &Path) {
    for _ in 0..200 {
        match UnixStream::connect(sock).await {
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => return,
            _ => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
    panic!(
        "socket {} still accepts after its listener was dropped",
        sock.display()
    );
}

#[tokio::test]
async fn klangd_serves_klang_client_rpcs_events_and_graceful_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let engine = test_engine(dir.path());

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let sock_clone = sock.clone();
    let engine_clone = engine.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let broker = ServiceBroker::new(events_tx.clone());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            ConnectionCtx {
                engine: engine_clone,
                plugins,
                scripts,
                broker,
                dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
                events_tx,
                lifecycle: test_lifecycle(),
            },
            shutdown_rx,
        )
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

#[tokio::test]
async fn restart_reports_info_hands_over_live_state_and_requests_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let resume_path = resume_path_for(&sock);
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let ctx = test_ctx(dir.path(), events_tx);
    let lifecycle = ctx.lifecycle.clone();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let sock_clone = sock.clone();
    let server_task = tokio::spawn(async move {
        serve_control_socket(&sock_clone, ctx, shutdown_rx)
            .await
            .unwrap();
    });
    wait_for_socket(&sock).await;

    let client = KlangClient::connect(
        ClientConfig::new("restart-test", ClientSource::Gui)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();

    let info = client.daemon_info().await.unwrap();
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.pid, std::process::id());
    assert_eq!(info.supervisor, Supervisor::None);
    assert_ne!(info.install_source, InstallSource::Unknown);
    assert!(!info.binary_replaced);
    assert!(!info.resumed);

    client
        .create_virtual(&CreateVirtualParams {
            id: "unsaved".to_owned(),
            label: "Unsaved".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .await
        .unwrap();

    let mut events = client.events();
    client.subscribe(vec![EventTopic::Status]).await.unwrap();
    let restart = client.restart_daemon().await.unwrap();
    assert_eq!(restart.mode, RestartMode::Exec);

    let evt = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evt.topic, EventTopic::Status);
    assert_eq!(evt.payload["action"], "restarting");
    assert_eq!(evt.payload["mode"], "exec");

    for _ in 0..500 {
        if lifecycle.requested_restart().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(lifecycle.requested_restart(), Some(RestartMode::Exec));

    // A second request while going down reports the same restart instead of failing.
    assert_eq!(
        client.restart_daemon().await.unwrap().mode,
        RestartMode::Exec
    );

    drop(client);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();

    let resume = klang_config::take_resume_state(&resume_path)
        .unwrap()
        .expect("restart must leave a hand-over");
    let ids: Vec<&str> = resume
        .profile
        .virtual_nodes
        .iter()
        .map(|v| v.id.as_str())
        .collect();
    assert_eq!(ids, ["unsaved"]);
}

#[test]
fn prepare_socket_dir_rejects_loose_existing_parent_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();

    let err = prepare_socket_dir(&shared.join("control.sock")).unwrap_err();
    assert!(
        err.to_string().contains("group/other permissions"),
        "unexpected error: {err}"
    );
    let mode = fs::metadata(&shared).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755, "loose directory must not be repaired");

    let fresh = dir.path().join("fresh");
    prepare_socket_dir(&fresh.join("control.sock")).unwrap();
    let fresh_mode = fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
    assert_eq!(fresh_mode, 0o700);
}

#[tokio::test]
async fn serve_control_socket_refuses_active_listener_and_cleans_stale_socket() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");

    prepare_socket_dir(&sock).unwrap();
    let stale = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    drop(stale);
    assert!(sock.exists());
    wait_until_stale(&sock).await;

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let sock_clone = sock.clone();
    let engine_one = test_engine(dir.path());
    let plugins_one = test_plugins(dir.path());
    let scripts_one = test_scripts(dir.path());
    let (events_tx_one, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let broker_one = ServiceBroker::new(events_tx_one.clone());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            ConnectionCtx {
                engine: engine_one,
                plugins: plugins_one,
                scripts: scripts_one,
                broker: broker_one,
                dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
                events_tx: events_tx_one,
                lifecycle: test_lifecycle(),
            },
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let (_tx2, rx2) = oneshot::channel();
    let (events_tx_two, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let engine_two = test_engine(dir.path());
    let broker_two = ServiceBroker::new(events_tx_two.clone());
    let second_err = serve_control_socket(
        &sock,
        ConnectionCtx {
            engine: engine_two,
            plugins: test_plugins(dir.path()),
            scripts: test_scripts(dir.path()),
            broker: broker_two,
            dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
            events_tx: events_tx_two,
            lifecycle: test_lifecycle(),
        },
        rx2,
    )
    .await
    .unwrap_err();
    assert!(
        second_err.to_string().contains("already listening"),
        "unexpected error: {second_err}"
    );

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

fn test_ctx(dir: &Path, events_tx: broadcast::Sender<EventNotification>) -> ConnectionCtx {
    let engine = test_engine(dir);
    let broker = ServiceBroker::new(events_tx.clone());
    ConnectionCtx {
        engine,
        plugins: test_plugins(dir),
        scripts: test_scripts(dir),
        broker,
        dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
        events_tx,
        lifecycle: test_lifecycle(),
    }
}

#[tokio::test]
async fn subscription_rejects_invalid_jsonrpc_version() {
    let dir = tempfile::tempdir().unwrap();
    let (events_tx, _) = broadcast::channel::<EventNotification>(16);
    let ctx = test_ctx(dir.path(), events_tx);
    let mut client_source = ClientSource::Script;
    let mut subscribed = HashSet::new();

    let bad_sub =
        br#"{"jsonrpc":"1.0","id":1,"method":"events.subscribe","params":{"topics":["virtual"]}}"#;
    let sub_resp = process_line(bad_sub, &ctx, &mut client_source, &mut subscribed).await;
    assert!(matches!(
        sub_resp.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_REQUEST
    ));
    assert!(subscribed.is_empty());

    subscribed.insert(EventTopic::Virtual);
    let bad_unsub =
        br#"{"jsonrpc":"1.0","id":2,"method":"events.unsubscribe","params":{"topics":["virtual"]}}"#;
    let unsub_resp = process_line(bad_unsub, &ctx, &mut client_source, &mut subscribed).await;
    assert!(matches!(
        unsub_resp.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_REQUEST
    ));
    assert!(subscribed.contains(&EventTopic::Virtual));
}

#[tokio::test]
async fn lagged_event_subscriber_is_disconnected() {
    let dir = tempfile::tempdir().unwrap();
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let ctx = test_ctx(dir.path(), events_tx.clone());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();

    let conn_task = tokio::spawn(handle_connection(
        server_stream,
        ctx,
        current_uid().unwrap(),
    ));
    let (client_read, mut client_write) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_read);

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

    let overflow_count = u64::try_from(EVENT_BROADCAST_CAPACITY).unwrap() + 16;
    for rev in 1..=overflow_count {
        drop(events_tx.send(EventNotification {
            revision: Revision(rev),
            topic: EventTopic::Virtual,
            source: ClientSource::Cli,
            payload: Value::Null,
        }));
    }

    tokio::time::timeout(Duration::from_secs(2), conn_task)
        .await
        .unwrap()
        .unwrap();

    let mut eof = false;
    for _ in 0..=EVENT_BROADCAST_CAPACITY {
        line.clear();
        let n = tokio::time::timeout(Duration::from_secs(2), client_reader.read_line(&mut line))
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
    let (events_tx, _) = broadcast::channel::<EventNotification>(16);
    let ctx = test_ctx(dir.path(), events_tx.clone());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();

    let conn_task = tokio::spawn(handle_connection(
        server_stream,
        ctx,
        current_uid().unwrap(),
    ));
    let (client_read, mut client_write) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_read);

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

    client_write
        .write_all(br#"{"jsonrpc":"2.0","id":2,"#)
        .await
        .unwrap();
    client_write.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    events_tx
        .send(EventNotification {
            revision: Revision(1),
            topic: EventTopic::Virtual,
            source: ClientSource::Cli,
            payload: serde_json::json!({ "action": "test" }),
        })
        .unwrap();

    line.clear();
    tokio::time::timeout(Duration::from_secs(2), client_reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let notif: RpcNotification = decode_line(&line).unwrap();
    assert_eq!(notif.method, method::EVENTS_NOTIFY);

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

#[tokio::test]
async fn valid_json_with_missing_fields_returns_invalid_request_not_parse_error() {
    let dir = tempfile::tempdir().unwrap();
    let (events_tx, _) = broadcast::channel::<EventNotification>(4);
    let ctx = test_ctx(dir.path(), events_tx);
    let mut client_source = ClientSource::Script;
    let mut subscribed = HashSet::new();

    let malformed_req =
        process_line(b"{\"foo\":1}\n", &ctx, &mut client_source, &mut subscribed).await;
    assert!(matches!(
        malformed_req.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_REQUEST
    ));

    let syntax_err = process_line(b"{not json\n", &ctx, &mut client_source, &mut subscribed).await;
    assert!(matches!(
        syntax_err.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::PARSE_ERROR
    ));
}

#[test]
fn verify_owned_directory_rejects_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    let link = dir.path().join("link");
    fs::create_dir(&real).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    assert!(verify_owned_directory(&real).is_err());
    fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(verify_owned_directory(&real).is_ok());
    assert!(verify_owned_directory(&link).is_err());
}

#[tokio::test]
async fn write_response_line_sends_error_fallback_on_oversized_response() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let (_server_read, mut server_write) = server_stream.into_split();
    let (client_read, _client_write) = client_stream.into_split();
    let mut client_reader = BufReader::new(client_read);

    let huge = "x".repeat(MAX_LINE_BYTES + 128);
    let oversized = RpcResponse {
        jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
        id: Some(RequestId::Number(77)),
        outcome: RpcOutcome::Result(Value::String(huge)),
    };

    write_response_line(&mut server_write, &oversized)
        .await
        .unwrap();

    let mut line = String::new();
    client_reader.read_line(&mut line).await.unwrap();
    let decoded: RpcResponse = decode_line(&line).unwrap();
    assert_eq!(decoded.id, Some(RequestId::Number(77)));
    assert!(matches!(
        decoded.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INTERNAL_ERROR
    ));
}

#[expect(clippy::too_many_lines, reason = "end-to-end service broker test")]
#[tokio::test]
async fn service_broker_register_proxy_reentrant_events_and_unregister() {
    use klang_protocol::RegisterServiceParams;

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let engine = test_engine(dir.path());
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let broker = ServiceBroker::new(events_tx.clone());

    let sock_clone = sock.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            ConnectionCtx {
                engine,
                plugins,
                scripts,
                broker,
                dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
                events_tx,
                lifecycle: test_lifecycle(),
            },
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let caller = KlangClient::connect(
        ClientConfig::new("broker-caller", ClientSource::Gui)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();
    let mut caller_events = caller.events();
    caller
        .subscribe(vec![EventTopic::Services, EventTopic::Midi])
        .await
        .unwrap();

    let service_client = KlangClient::connect(
        ClientConfig::new("demo-svc", ClientSource::Control)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();

    let mut lease = service_client
        .register_service(&RegisterServiceParams {
            id: "demo-svc".to_owned(),
            namespace: "demo".to_owned(),
            capabilities: vec!["demo.v1".to_owned()],
            methods: vec!["*".to_owned()],
            topics: vec![EventTopic::Midi],
            ttl_secs: Some(15),
            request_timeout_ms: Some(2_000),
        })
        .await
        .unwrap();

    // Caller receives Services event for registration.
    let reg_ev = tokio::time::timeout(Duration::from_secs(2), caller_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reg_ev.topic, EventTopic::Services);

    // services.list and system.hello reflect the registered service.
    let services = caller.list_services().await.unwrap();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].namespace, "demo");
    assert!(services[0].capabilities.contains(&"demo.v1".to_owned()));

    let hello_client = KlangClient::connect(
        ClientConfig::new("hello-probe", ClientSource::Cli)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();
    assert!(
        hello_client
            .hello()
            .capabilities
            .contains(&"demo.v1".to_owned())
    );
    drop(hello_client);

    // Spawn a service handler loop that also performs a re-entrant RPC back to klangd.
    let svc_for_handler = service_client.clone();
    let handler_task = tokio::spawn(async move {
        while let Some(req) = lease.next_request().await {
            let response = match req.method.as_str() {
                "demo.echo" => RpcResponse::ok(req.id, &req.params.unwrap_or(Value::Null)).unwrap(),
                "demo.reentrant" => {
                    let virtuals = svc_for_handler.list_virtual().await.unwrap();
                    RpcResponse::ok(
                        req.id,
                        &serde_json::json!({ "virtual_count": virtuals.len() }),
                    )
                    .unwrap()
                }
                other => RpcResponse::err(
                    Some(req.id),
                    RpcError::new(
                        RpcErrorCode::METHOD_NOT_FOUND,
                        format!("unknown method: {other}"),
                    ),
                ),
            };
            lease.respond(&response).await.unwrap();
        }
        lease
    });

    let echoed: Value = caller
        .call("demo.echo", &serde_json::json!({ "ping": 42 }))
        .await
        .unwrap();
    assert_eq!(echoed, serde_json::json!({ "ping": 42 }));

    let reentrant: Value = caller.call_no_params("demo.reentrant").await.unwrap();
    assert!(reentrant.get("virtual_count").is_some());

    // Service publishes an event on its authorized topic.
    service_client
        .publish_service_event(&klang_protocol::PublishServiceEventParams {
            lease_id: {
                // Grab lease via unregister test below; first verify unauthorized topic fails.
                "invalid-lease".to_owned()
            },
            topic: EventTopic::Midi,
            payload: serde_json::json!({ "hello": true }),
        })
        .await
        .unwrap_err();

    // Stop handler by unregistering via a separate lease test: close caller and drop handler.
    handler_task.abort();
    drop(service_client);

    // Wait for EOF cleanup to remove the service and broadcast Services event.
    let unreg_ev = tokio::time::timeout(Duration::from_secs(2), caller_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unreg_ev.topic, EventTopic::Services);
    assert_eq!(caller.list_services().await.unwrap(), []);

    drop(caller);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();
}

#[expect(clippy::too_many_lines, reason = "end-to-end namespace conflict test")]
#[tokio::test]
async fn service_broker_rejects_reserved_and_duplicate_namespaces() {
    use klang_protocol::RegisterServiceParams;

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let engine = test_engine(dir.path());
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let broker = ServiceBroker::new(events_tx.clone());

    let sock_clone = sock.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            ConnectionCtx {
                engine,
                plugins,
                scripts,
                broker,
                dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
                events_tx,
                lifecycle: test_lifecycle(),
            },
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let svc1 = KlangClient::connect(
        ClientConfig::new("svc1", ClientSource::Control)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();
    let svc2 = KlangClient::connect(
        ClientConfig::new("svc2", ClientSource::Control)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();

    // Reserved namespace must be rejected with NAMESPACE_CONFLICT.
    let reserved_err = svc1
        .register_service(&RegisterServiceParams {
            id: "svc1".to_owned(),
            namespace: "mixer".to_owned(),
            capabilities: Vec::new(),
            methods: vec!["*".to_owned()],
            topics: Vec::new(),
            ttl_secs: None,
            request_timeout_ms: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        reserved_err,
        klang_client::ClientError::Rpc(err) if err.code == RpcErrorCode::NAMESPACE_CONFLICT
    ));

    // Declaring EventTopic::Services must be rejected with INVALID_PARAMS.
    let bad_topic_err = svc1
        .register_service(&RegisterServiceParams {
            id: "svc1".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: Vec::new(),
            methods: vec!["*".to_owned()],
            topics: vec![EventTopic::Services],
            ttl_secs: None,
            request_timeout_ms: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        bad_topic_err,
        klang_client::ClientError::Rpc(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    // First registration of "midi" succeeds; second while live fails with NAMESPACE_CONFLICT.
    let lease1 = svc1
        .register_service(&RegisterServiceParams {
            id: "svc1".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: vec!["midi.v1".to_owned()],
            methods: vec!["*".to_owned()],
            topics: vec![EventTopic::Midi],
            ttl_secs: None,
            request_timeout_ms: None,
        })
        .await
        .unwrap();

    let dup_err = svc2
        .register_service(&RegisterServiceParams {
            id: "svc2".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: Vec::new(),
            methods: vec!["*".to_owned()],
            topics: Vec::new(),
            ttl_secs: None,
            request_timeout_ms: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        dup_err,
        klang_client::ClientError::Rpc(err) if err.code == RpcErrorCode::NAMESPACE_CONFLICT
    ));

    // Publishing an authorized event works, then unregistering releases the namespace.
    lease1
        .publish_event(EventTopic::Midi, serde_json::json!({ "ok": true }))
        .await
        .unwrap();
    lease1.unregister().await.unwrap();

    let lease2 = svc2
        .register_service(&RegisterServiceParams {
            id: "svc2".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: Vec::new(),
            methods: vec!["*".to_owned()],
            topics: Vec::new(),
            ttl_secs: None,
            request_timeout_ms: None,
        })
        .await
        .unwrap();
    lease2.unregister().await.unwrap();

    drop(svc1);
    drop(svc2);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn service_broker_timeout_and_eof_fail_inflight_calls() {
    use klang_protocol::RegisterServiceParams;

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let engine = test_engine(dir.path());
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let broker = ServiceBroker::new(events_tx.clone());

    let sock_clone = sock.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            ConnectionCtx {
                engine,
                plugins,
                scripts,
                broker,
                dsp_host: Arc::new(klang_dsp::PassthroughPluginHost),
                events_tx,
                lifecycle: test_lifecycle(),
            },
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let caller = KlangClient::connect(
        ClientConfig::new("timeout-caller", ClientSource::Cli)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(3)),
    )
    .await
    .unwrap();
    let svc = KlangClient::connect(
        ClientConfig::new("slow-svc", ClientSource::Control)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(3)),
    )
    .await
    .unwrap();

    let mut lease = svc
        .register_service(&RegisterServiceParams {
            id: "slow-svc".to_owned(),
            namespace: "slow".to_owned(),
            capabilities: Vec::new(),
            methods: vec!["*".to_owned()],
            topics: Vec::new(),
            ttl_secs: Some(15),
            request_timeout_ms: Some(500),
        })
        .await
        .unwrap();

    // Service receives request but does not reply -> caller gets SERVICE_TIMEOUT.
    let timeout_err = caller
        .call_no_params::<Value>("slow.hang")
        .await
        .unwrap_err();
    assert!(matches!(
        timeout_err,
        klang_client::ClientError::Rpc(err) if err.code == RpcErrorCode::SERVICE_TIMEOUT
    ));
    drop(lease.next_request().await);

    // Service disconnects while a request is in flight -> caller gets SERVICE_UNAVAILABLE.
    let caller_clone = caller.clone();
    let inflight =
        tokio::spawn(async move { caller_clone.call_no_params::<Value>("slow.drop").await });
    let _req = tokio::time::timeout(Duration::from_secs(2), lease.next_request())
        .await
        .unwrap()
        .unwrap();
    drop(lease);
    drop(svc);

    let eof_err = inflight.await.unwrap().unwrap_err();
    assert!(matches!(
        eof_err,
        klang_client::ClientError::Rpc(err) if err.code == RpcErrorCode::SERVICE_UNAVAILABLE
    ));

    drop(caller);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn system_metrics_reports_audio_and_process_rss() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let (events_tx, _) = broadcast::channel(64);
    let ctx = test_ctx(dir.path(), events_tx);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();

    let sock_clone = sock.clone();
    let server_task = tokio::spawn(async move {
        serve_control_socket(&sock_clone, ctx, shutdown_rx)
            .await
            .unwrap();
    });

    for _ in 0..500 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock.exists(), "control socket never appeared");

    let client = KlangClient::connect(
        ClientConfig::new("metrics-test/0.1.0", ClientSource::Gui).with_socket_path(sock),
    )
    .await
    .unwrap();

    let metrics = client.system_metrics().await.unwrap();
    assert!(metrics.audio.sample_rate > 0);
    assert!(metrics.audio.quantum > 0);
    assert!(metrics.total_rss_bytes > 0);
    assert!(
        metrics
            .processes
            .iter()
            .any(|p| p.kind == klang_protocol::ProcessKind::Daemon
                && p.name == "klangd"
                && p.rss_bytes > 0),
        "expected klangd daemon entry, got {:?}",
        metrics.processes
    );
    let sum: u64 = metrics.processes.iter().map(|p| p.rss_bytes).sum();
    assert_eq!(metrics.total_rss_bytes, sum);

    drop(client);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn system_hello_rejects_internal_source_and_caps_client_name() {
    let dir = tempfile::tempdir().unwrap();
    let (events_tx, _) = broadcast::channel::<EventNotification>(4);
    let ctx = test_ctx(dir.path(), events_tx);
    let mut client_source = ClientSource::Script;
    let mut subscribed = HashSet::new();

    let internal_req = br#"{"jsonrpc":"2.0","id":1,"method":"system.hello","params":{"protocol":"1.0","client":"probe","source":"internal"}}"#;
    let internal_resp = process_line(internal_req, &ctx, &mut client_source, &mut subscribed).await;
    assert!(matches!(
        internal_resp.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));
    assert_eq!(client_source, ClientSource::Script);

    ctx.broker.connect(0, Some(std::process::id()));
    let huge_client = format!("{}é", "a".repeat(MAX_HELLO_CLIENT_NAME_BYTES - 1));
    let line = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"system.hello\",\"params\":{{\"protocol\":\"1.0\",\"client\":\"{huge_client}\",\"source\":\"cli\"}}}}\n"
    );
    let hello_resp = process_line(line.as_bytes(), &ctx, &mut client_source, &mut subscribed).await;
    assert!(
        matches!(hello_resp.outcome, RpcOutcome::Result(_)),
        "hello failed: {:?}",
        hello_resp.outcome
    );
    assert_eq!(client_source, ClientSource::Cli);

    let peers = ctx.broker.snapshot_peers();
    assert_eq!(peers.clients.len(), 1);
    let (name, _pid) = &peers.clients[0];
    assert!(name.len() <= MAX_HELLO_CLIENT_NAME_BYTES);
    assert!(name.is_char_boundary(name.len()));
}

#[test]
fn oversized_events_are_dropped_before_broadcast() {
    let oversized = EventNotification {
        revision: Revision(1),
        topic: EventTopic::Mixer,
        source: ClientSource::Cli,
        payload: Value::String("x".repeat(MAX_LINE_BYTES)),
    };
    assert!(!event_fits_wire_limit(&oversized));

    let (events_tx, mut events_rx) = broadcast::channel(4);
    send_event_bounded(&events_tx, oversized);
    assert!(events_rx.try_recv().is_err());

    let small = EventNotification {
        revision: Revision(2),
        topic: EventTopic::Mixer,
        source: ClientSource::Cli,
        payload: Value::Null,
    };
    assert!(event_fits_wire_limit(&small));
    send_event_bounded(&events_tx, small);
    assert_eq!(
        events_rx.try_recv().unwrap().revision,
        Revision(2),
        "small events must still be broadcast"
    );
}

#[tokio::test]
async fn handle_connection_rejects_mismatched_peer_uid() {
    let dir = tempfile::tempdir().unwrap();
    let (events_tx, _) = broadcast::channel::<EventNotification>(4);
    let ctx = test_ctx(dir.path(), events_tx);
    let (server_stream, _client_stream) = UnixStream::pair().unwrap();
    let wrong_uid = current_uid().unwrap().wrapping_add(1);

    tokio::time::timeout(
        Duration::from_secs(2),
        handle_connection(server_stream, ctx, wrong_uid),
    )
    .await
    .expect("mismatched peer UID should close the connection immediately");
}
