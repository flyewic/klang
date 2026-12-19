use klang_protocol::Revision;

use super::*;

#[test]
fn undo_redo_payload_detection_matches_history_events() {
    assert!(is_undo_redo_payload(&serde_json::json!({ "undo": [] })));
    assert!(is_undo_redo_payload(&serde_json::json!({ "redo": [] })));
    assert!(!is_undo_redo_payload(
        &serde_json::json!({ "action": "undo" })
    ));
    assert!(!is_undo_redo_payload(&JsonValue::Null));
    assert!(!is_undo_redo_payload(
        &serde_json::json!({ "gain_db": -6.0 })
    ));
}

#[test]
fn luau_strict_script_loads_and_dispatches_mutations() {
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("auto-duck.luau");
    fs::write(
        &script_path,
        r#"--!strict
klang.on("mixer", function(evt: any)
klang.set_gain("music", -6.0)
klang.set_mute("comms", "disable")
klang.log("info", "ducked music on rev " .. tostring(evt.revision))
end)
"#,
    )
    .unwrap();

    // Also write a .d.luau file and confirm discovery skips it.
    fs::write(dir.path().join("klang.d.luau"), KLANG_LUAU_TYPES).unwrap();

    let host = ScriptHost::new(dir.path().to_path_buf());
    let list = host.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "auto-duck");
    assert!(list[0].loaded);
    assert_eq!(list[0].hooks, vec!["mixer"]);

    let evt = EventNotification {
        revision: Revision(42),
        topic: EventTopic::Mixer,
        source: ClientSource::Cli,
        payload: JsonValue::Null,
    };
    let mutations = host.run_hooks_for_event(&evt);
    assert_eq!(mutations.len(), 2);
    assert_eq!(mutations[0].0, "auto-duck");
    assert!(matches!(
        &mutations[0].1,
        ScriptMutation::SetGain { target, gain_db } if target == "music" && (gain_db.get() - (-6.0)).abs() < 1e-6
    ));
}

#[test]
fn luau_sandbox_blocks_require_infinite_loops_and_top_level_mutations() {
    let req_res = check_luau_source("escape.luau", "--!strict\nrequire('../../etc/passwd')\n");
    assert!(!req_res.ok, "require must be blocked in sandbox");

    let top_mut = check_luau_source("top.luau", "--!strict\nklang.set_gain('music', -3.0)\n");
    assert!(!top_mut.ok, "top-level mutations must be rejected");

    let loop_res = check_luau_source("hang.luau", "while true do end");
    assert!(!loop_res.ok);
    assert_ne!(loop_res.errors, Vec::<String>::new());
    assert!(
        loop_res.warnings.iter().any(|w| w.contains("--!strict")),
        "expected missing --!strict warning"
    );

    let bad_hook = check_luau_source(
        "bad.luau",
        "--!strict\nklang.on(\"nonexistent.event\", function() end)\n",
    );
    assert!(!bad_hook.ok);
    assert_eq!(bad_hook.warnings, Vec::<String>::new());
}

#[test]
fn klang_d_luau_matches_valid_events_and_client_sources() {
    for &topic in EventTopic::ALL {
        if is_hookable_topic(topic) {
            let evt = topic.as_str();
            assert!(
                KLANG_LUAU_TYPES.contains(&format!("\"{evt}\"")),
                "klang.d.luau missing event {evt:?}"
            );
        }
    }
    assert!(
        !KLANG_LUAU_TYPES.contains("\"history\""),
        "klang.d.luau must not advertise skipped history topic"
    );
    let all_sources = [
        ClientSource::Cli,
        ClientSource::Agent,
        ClientSource::Gui,
        ClientSource::Control,
        ClientSource::Script,
        ClientSource::Internal,
    ];
    for src in all_sources {
        let encoded = serde_json::to_string(&src).unwrap();
        assert!(
            KLANG_LUAU_TYPES.contains(&encoded),
            "klang.d.luau missing ClientSource {encoded}"
        );
    }
}

#[test]
fn scripts_check_confines_path_to_scripts_dir() {
    let dir = tempfile::tempdir().unwrap();
    let scripts_dir = dir.path().join("scripts");
    fs::create_dir(&scripts_dir).unwrap();
    let inside = scripts_dir.join("ok.luau");
    fs::write(&inside, "--!strict\nklang.on('mixer', function() end)\n").unwrap();

    let outside = dir.path().join("outside.luau");
    fs::write(&outside, "--!strict\n").unwrap();

    let host = ScriptHost::new(scripts_dir);
    let ok = host
        .check(&ScriptCheckParams {
            path: Some("ok.luau".to_owned()),
            source: None,
        })
        .unwrap();
    assert!(ok.ok);

    let err = host.check(&ScriptCheckParams {
        path: Some(outside.display().to_string()),
        source: None,
    });
    assert!(
        err.is_err(),
        "scripts.check must reject paths outside scripts_dir"
    );

    let traversal = host.check(&ScriptCheckParams {
        path: Some("../outside.luau".to_owned()),
        source: None,
    });
    assert!(traversal.is_err(), "scripts.check must reject .. traversal");
}

#[test]
fn enforces_max_mutations_and_blocks_klang_on_inside_callback() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("limits.luau"),
        r#"--!strict
klang.on("mixer", function()
for i = 1, 40 do
    klang.set_gain("music", -3.0)
end
end)
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("nested_on.luau"),
        r#"--!strict
klang.on("mixer", function()
klang.on("route", function() end)
end)
"#,
    )
    .unwrap();

    let host = ScriptHost::new(dir.path().to_path_buf());
    let evt = EventNotification {
        revision: Revision(1),
        topic: EventTopic::Mixer,
        source: ClientSource::Cli,
        payload: JsonValue::Null,
    };
    let mutations = host.run_hooks_for_event(&evt);
    assert_eq!(mutations.len(), 0);
    let infos = host.list();
    assert!(
        infos
            .iter()
            .find(|s| s.name == "limits")
            .and_then(|s| s.last_error.as_deref())
            .is_some_and(|e| e.contains("32 mutations")),
        "expected max mutations error"
    );
    assert!(
        infos
            .iter()
            .find(|s| s.name == "nested_on")
            .and_then(|s| s.last_error.as_deref())
            .is_some_and(|e| e.contains("top-level load time")),
        "expected klang.on inside callback error"
    );
}

#[tokio::test]
async fn dispatch_event_executes_mutations_and_guards_recursion() {
    let dir = tempfile::tempdir().unwrap();
    let scripts_dir = dir.path().join("scripts");
    fs::create_dir(&scripts_dir).unwrap();
    fs::write(
        scripts_dir.join("mute_music.luau"),
        r#"--!strict
klang.on("mixer", function()
klang.set_mute("music", "enable")
end)
"#,
    )
    .unwrap();

    let host = ScriptHost::new(scripts_dir);
    let store = klang_config::ConfigStore::new(dir.path().join("cfg"));
    let backend = Box::new(klang_pw::MockPipeWire::seeded_desktop());
    let mut engine = klang_engine::KlangEngine::new(backend, store);
    let create_req = RpcRequest::new(
        1_i64,
        method::VIRTUAL_CREATE,
        &serde_json::json!({
            "id": "music",
            "label": "Music",
            "kind": "sink"
        }),
    )
    .unwrap();
    assert!(matches!(
        engine
            .handle_request(ClientSource::Cli, &create_req)
            .response
            .outcome,
        RpcOutcome::Result(_)
    ));
    let (handle, thread) = EngineHandle::spawn(engine).unwrap();
    let (events_tx, mut events_rx) = broadcast::channel::<EventNotification>(16);

    // Script-originated event must be ignored (recursion guard).
    host.dispatch_event(
        &EventNotification {
            revision: Revision(1),
            topic: EventTopic::Mixer,
            source: ClientSource::Script,
            payload: JsonValue::Null,
        },
        &handle,
        &events_tx,
    )
    .await;
    assert!(events_rx.try_recv().is_err());

    // Undo/redo payload must be ignored.
    host.dispatch_event(
        &EventNotification {
            revision: Revision(2),
            topic: EventTopic::Mixer,
            source: ClientSource::Cli,
            payload: serde_json::json!({ "undo": [] }),
        },
        &handle,
        &events_tx,
    )
    .await;
    assert!(events_rx.try_recv().is_err());

    // Normal CLI mixer event triggers script mutation with ClientSource::Script.
    host.dispatch_event(
        &EventNotification {
            revision: Revision(3),
            topic: EventTopic::Mixer,
            source: ClientSource::Cli,
            payload: JsonValue::Null,
        },
        &handle,
        &events_tx,
    )
    .await;
    let emitted = events_rx.try_recv().expect("expected script-emitted event");
    assert_eq!(emitted.source, ClientSource::Script);
    assert_eq!(emitted.topic, EventTopic::Mixer);

    handle.shutdown().await;
    drop(handle);
    thread.join().unwrap();
}
