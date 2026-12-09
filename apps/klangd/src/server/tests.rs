//! Integration and framing tests for `klangd`'s `control.sock` server.

use std::time::Duration;

use klang_client::{ClientConfig, KlangClient};
use klang_config::ConfigStore;
use klang_engine::KlangEngine;
use klang_protocol::{
    CreateVirtualParams, Decibels, RequestId, Revision, RpcOutcome, SetGainParams, UndoRedoParams,
    VirtualNodeKind, decode_line,
};
use klang_pw::MockPipeWire;

use super::*;

fn test_scripts(dir: &Path) -> ScriptHost {
    ScriptHost::new(dir.join("scripts"))
}

fn test_midi(
    dir: &Path,
    engine: EngineHandle,
    events_tx: broadcast::Sender<EventNotification>,
) -> MidiHost {
    MidiHost::spawn(
        ConfigStore::new(dir.join("config")),
        engine,
        events_tx,
        crate::midi::MidiBackendMode::Offline,
    )
}

fn test_plugins(dir: &Path) -> PluginSupervisor {
    PluginSupervisor::new(
        vec![dir.join("plugins")],
        dir.join("runtime").join("control.sock"),
        dir.join("runtime").join("telemetry.sock"),
        dir.join("config"),
    )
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
    let engine_clone = engine.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let midi = test_midi(dir.path(), engine_clone.clone(), events_tx.clone());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            engine_clone,
            plugins,
            scripts,
            midi,
            events_tx,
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

#[test]
fn prepare_socket_dir_preserves_existing_parent_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();

    prepare_socket_dir(&shared.join("control.sock")).unwrap();
    let mode = fs::metadata(&shared).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);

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

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let sock_clone = sock.clone();
    let engine_one = test_engine(dir.path());
    let plugins_one = test_plugins(dir.path());
    let scripts_one = test_scripts(dir.path());
    let (events_tx_one, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let midi_one = test_midi(dir.path(), engine_one.clone(), events_tx_one.clone());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            engine_one,
            plugins_one,
            scripts_one,
            midi_one,
            events_tx_one,
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let (_tx2, rx2) = oneshot::channel();
    let (events_tx_two, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let engine_two = test_engine(dir.path());
    let midi_two = test_midi(dir.path(), engine_two.clone(), events_tx_two.clone());
    let second_err = serve_control_socket(
        &sock,
        engine_two,
        test_plugins(dir.path()),
        test_scripts(dir.path()),
        midi_two,
        events_tx_two,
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

#[tokio::test]
async fn subscription_rejects_invalid_jsonrpc_version() {
    let dir = tempfile::tempdir().unwrap();
    let engine = test_engine(dir.path());
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let (events_tx, _) = broadcast::channel::<EventNotification>(16);
    let midi = test_midi(dir.path(), engine.clone(), events_tx.clone());
    let mut client_source = ClientSource::Script;
    let mut subscribed = HashSet::new();

    let bad_sub =
        br#"{"jsonrpc":"1.0","id":1,"method":"events.subscribe","params":{"topics":["virtual"]}}"#;
    let sub_resp = process_line(
        bad_sub,
        &engine,
        &plugins,
        &scripts,
        &midi,
        &events_tx,
        &mut client_source,
        &mut subscribed,
    )
    .await;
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
        &plugins,
        &scripts,
        &midi,
        &events_tx,
        &mut client_source,
        &mut subscribed,
    )
    .await;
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
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let midi = test_midi(dir.path(), engine.clone(), events_tx.clone());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();

    let conn_task = tokio::spawn(handle_connection(
        server_stream,
        engine,
        plugins,
        scripts,
        midi,
        events_tx.clone(),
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
    let engine = test_engine(dir.path());
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let (events_tx, _) = broadcast::channel::<EventNotification>(16);
    let midi = test_midi(dir.path(), engine.clone(), events_tx.clone());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();

    let conn_task = tokio::spawn(handle_connection(
        server_stream,
        engine,
        plugins,
        scripts,
        midi,
        events_tx.clone(),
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
    let engine = test_engine(dir.path());
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let (events_tx, _) = broadcast::channel::<EventNotification>(4);
    let midi = test_midi(dir.path(), engine.clone(), events_tx.clone());
    let mut client_source = ClientSource::Script;
    let mut subscribed = HashSet::new();

    let malformed_req = process_line(
        b"{\"foo\":1}\n",
        &engine,
        &plugins,
        &scripts,
        &midi,
        &events_tx,
        &mut client_source,
        &mut subscribed,
    )
    .await;
    assert!(matches!(
        malformed_req.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_REQUEST
    ));

    let syntax_err = process_line(
        b"{not json\n",
        &engine,
        &plugins,
        &scripts,
        &midi,
        &events_tx,
        &mut client_source,
        &mut subscribed,
    )
    .await;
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
    std::os::unix::fs::symlink(&real, &link).unwrap();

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

#[expect(clippy::too_many_lines, reason = "end-to-end MIDI RPC lifecycle test")]
#[tokio::test]
async fn midi_rpcs_learn_and_dispatch_drive_engine_and_persist() {
    use crate::midi::router::MidiMessage;
    use klang_protocol::{
        AddMidiBindingParams, LoadMidiPresetParams, MidiAction, MidiBindingIdParams,
        MidiButtonMode, MidiMatcher, MidiTakeover, MidiTaper, SetMidiConfigParams,
        StartMidiLearnParams,
    };

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("runtime").join("control.sock");
    let engine = test_engine(dir.path());
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let midi = test_midi(dir.path(), engine.clone(), events_tx.clone());
    let midi_inject = midi.clone();

    let sock_clone = sock.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            engine,
            plugins,
            scripts,
            midi,
            events_tx,
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let client = KlangClient::connect(
        ClientConfig::new("midi-e2e", ClientSource::Gui)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();

    client
        .create_virtual(&CreateVirtualParams {
            id: "mic".to_owned(),
            label: "Mic".to_owned(),
            kind: VirtualNodeKind::Source,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .await
        .unwrap();

    let initial = client.midi_state().await.unwrap();
    assert_eq!(initial.bindings, []);
    assert_ne!(initial.presets.len(), 0);

    // Add a binding, update it, and adjust deadband.
    let mut added = client
        .add_midi_binding(&AddMidiBindingParams {
            label: Some("Mic Mute".to_owned()),
            enabled: true,
            device: None,
            matcher: MidiMatcher::Note {
                channel: 0,
                note: 36,
            },
            action: MidiAction::Mute {
                target: "mic".to_owned(),
                mode: MidiButtonMode::Toggle,
            },
        })
        .await
        .unwrap();
    added.label = Some("Mic Toggle Mute".to_owned());
    let updated = client.update_midi_binding(&added).await.unwrap();
    assert_eq!(updated.label.as_deref(), Some("Mic Toggle Mute"));

    let cfg_state = client
        .set_midi_config(&SetMidiConfigParams {
            idle_deadband: Some(4),
        })
        .await
        .unwrap();
    assert_eq!(cfg_state.idle_deadband, 4);

    // Start MIDI Learn for a gain fader and inject a CC move.
    let learning = client
        .start_midi_learn(&StartMidiLearnParams {
            binding_id: None,
            action: Some(MidiAction::Gain {
                target: "mic".to_owned(),
                min_db: -60.0,
                max_db: 6.0,
                taper: MidiTaper::Linear,
                takeover: MidiTakeover::Immediate,
            }),
        })
        .await
        .unwrap();
    assert!(learning.learning.is_some());

    midi_inject
        .inject_message(
            "20:0",
            "Test Controller",
            MidiMessage::ControlChange {
                channel: 0,
                controller: 7,
                value: 20,
            },
        )
        .await;
    midi_inject
        .inject_message(
            "20:0",
            "Test Controller",
            MidiMessage::ControlChange {
                channel: 0,
                controller: 7,
                value: 30,
            },
        )
        .await;

    let after_learn = client.midi_state().await.unwrap();
    assert!(after_learn.learning.is_none());
    assert_eq!(after_learn.bindings.len(), 2);

    // Trigger mute via injected NoteOn and verify engine state mutated.
    midi_inject
        .inject_message(
            "20:0",
            "Test Controller",
            MidiMessage::NoteOn {
                channel: 0,
                note: 36,
                velocity: 127,
            },
        )
        .await;
    let virtuals = client.list_virtual().await.unwrap();
    assert!(virtuals.iter().any(|v| v.id == "mic" && v.muted));

    // Load preset (replaces existing bindings -> 5) and remove one binding.
    let preset_state = client
        .load_midi_preset(&LoadMidiPresetParams {
            preset: "sz-minicontrol".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(preset_state.bindings.len(), 5);
    let first_id = preset_state.bindings[0].id.clone();
    client
        .remove_midi_binding(&MidiBindingIdParams { id: first_id })
        .await
        .unwrap();
    assert_eq!(client.midi_state().await.unwrap().bindings.len(), 4);

    // Verify midi.toml persisted on disk.
    let store = ConfigStore::new(dir.path().join("config"));
    let persisted = store.load_midi().unwrap();
    assert_eq!(persisted.idle_deadband, 4);
    assert_eq!(persisted.bindings.len(), 4);

    drop(client);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn midi_learn_rejects_invalid_action_and_broken_toml_is_not_overwritten() {
    use klang_protocol::{
        MidiAction, MidiTakeover, MidiTaper, SetMidiConfigParams, StartMidiLearnParams,
    };

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("config");
    fs::create_dir_all(&cfg_dir).unwrap();
    let broken_path = cfg_dir.join("midi.toml");
    let broken_raw = "idle_deadband = 999\n";
    fs::write(&broken_path, broken_raw).unwrap();

    let sock = dir.path().join("runtime").join("control.sock");
    let engine = test_engine(dir.path());
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_BROADCAST_CAPACITY);
    let midi = test_midi(dir.path(), engine.clone(), events_tx.clone());

    let sock_clone = sock.clone();
    let plugins = test_plugins(dir.path());
    let scripts = test_scripts(dir.path());
    let server_task = tokio::spawn(async move {
        serve_control_socket(
            &sock_clone,
            engine,
            plugins,
            scripts,
            midi,
            events_tx,
            shutdown_rx,
        )
        .await
        .unwrap();
    });
    wait_for_socket(&sock).await;

    let client = KlangClient::connect(
        ClientConfig::new("midi-guard", ClientSource::Gui)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2)),
    )
    .await
    .unwrap();

    // Invalid action must be rejected before starting learn.
    let learn_err = client
        .start_midi_learn(&StartMidiLearnParams {
            binding_id: None,
            action: Some(MidiAction::Gain {
                target: String::new(),
                min_db: -60.0,
                max_db: 6.0,
                taper: MidiTaper::AudioDb,
                takeover: MidiTakeover::Pickup,
            }),
        })
        .await
        .unwrap_err();
    assert!(learn_err.to_string().contains("empty"));

    // Mutating config must refuse to overwrite the invalid midi.toml and roll back deadband.
    assert!(
        client
            .set_midi_config(&SetMidiConfigParams {
                idle_deadband: Some(5),
            })
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&broken_path).unwrap(), broken_raw);
    assert_eq!(client.midi_state().await.unwrap().idle_deadband, 2);

    drop(client);
    shutdown_tx.send(()).unwrap();
    server_task.await.unwrap();
}
