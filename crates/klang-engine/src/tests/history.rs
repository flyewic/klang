//! Integration tests for `history.batch`, revision guards, and undo/redo topic events.

use klang_protocol::{
    BatchOperation, BatchParams, ClientSource, CreateVirtualParams, Decibels, EventTopic,
    HistoryEntry, Revision, RpcErrorCode, RpcOutcome, SetGainParams, ToggleAction,
    ToggleTargetParams, UndoRedoParams, VirtualNodeKind, methods::method,
};

use super::{call, call_ok, test_engine};

#[test]
fn batch_enforces_revision_and_rolls_back_on_error() {
    let (_dir, mut engine) = test_engine();

    let conflict = call(
        &mut engine,
        ClientSource::Agent,
        method::HISTORY_BATCH,
        serde_json::to_value(BatchParams {
            label: "bad rev".to_owned(),
            expected_revision: Some(Revision(99)),
            operations: Vec::new(),
        })
        .unwrap(),
    );
    assert!(matches!(
        conflict.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::REVISION_CONFLICT
    ));

    let current_rev = engine.revision();
    let failed = call(
        &mut engine,
        ClientSource::Agent,
        method::HISTORY_BATCH,
        serde_json::to_value(BatchParams {
            label: "atomic rollback".to_owned(),
            expected_revision: Some(current_rev),
            operations: vec![
                BatchOperation {
                    method: method::VIRTUAL_CREATE.to_owned(),
                    params: serde_json::to_value(CreateVirtualParams {
                        id: "temp".to_owned(),
                        label: "Temp".to_owned(),
                        kind: VirtualNodeKind::Sink,
                        channels: 2,
                        color: None,
                        dsp: Vec::new(),
                    })
                    .unwrap(),
                },
                BatchOperation {
                    method: method::MIXER_SET_GAIN.to_owned(),
                    params: serde_json::to_value(SetGainParams {
                        target: "temp".to_owned(),
                        gain_db: Decibels::new(99.0).unwrap(),
                    })
                    .unwrap(),
                },
            ],
        })
        .unwrap(),
    );
    assert!(matches!(
        failed.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let list = call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        serde_json::Value::Null,
    );
    let RpcOutcome::Result(val) = list.response.outcome else {
        panic!("expected list result");
    };
    assert_eq!(val.as_array().unwrap().len(), 0);
}

#[test]
fn batch_undo_and_redo_emit_affected_topic_events_and_history_list_keeps_redo() {
    let (_dir, mut engine) = test_engine();
    let batch_out = call(
        &mut engine,
        ClientSource::Agent,
        method::HISTORY_BATCH,
        serde_json::to_value(BatchParams {
            label: "setup comms".to_owned(),
            expected_revision: None,
            operations: vec![
                BatchOperation {
                    method: method::VIRTUAL_CREATE.to_owned(),
                    params: serde_json::to_value(CreateVirtualParams {
                        id: "comms".to_owned(),
                        label: "Comms".to_owned(),
                        kind: VirtualNodeKind::Sink,
                        channels: 2,
                        color: None,
                        dsp: Vec::new(),
                    })
                    .unwrap(),
                },
                BatchOperation {
                    method: method::MIXER_SET_MUTE.to_owned(),
                    params: serde_json::to_value(ToggleTargetParams {
                        target: "comms".to_owned(),
                        action: ToggleAction::Enable,
                    })
                    .unwrap(),
                },
            ],
        })
        .unwrap(),
    );
    assert!(matches!(batch_out.response.outcome, RpcOutcome::Result(_)));
    let batch_topics: Vec<EventTopic> = batch_out.events.iter().map(|e| e.topic).collect();
    assert!(batch_topics.contains(&EventTopic::Virtual));
    assert!(batch_topics.contains(&EventTopic::Mixer));
    assert!(batch_topics.contains(&EventTopic::History));

    let undo_out = call(
        &mut engine,
        ClientSource::Gui,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let undo_topics: Vec<EventTopic> = undo_out.events.iter().map(|e| e.topic).collect();
    assert!(undo_topics.contains(&EventTopic::Virtual));
    assert!(undo_topics.contains(&EventTopic::History));

    let entries: Vec<HistoryEntry> = call_ok(
        &mut engine,
        ClientSource::Gui,
        method::HISTORY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].label, "setup comms");

    let redo_out = call(
        &mut engine,
        ClientSource::Gui,
        method::HISTORY_REDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let redo_topics: Vec<EventTopic> = redo_out.events.iter().map(|e| e.topic).collect();
    assert!(redo_topics.contains(&EventTopic::Virtual));
    assert!(redo_topics.contains(&EventTopic::Mixer));
    assert!(redo_topics.contains(&EventTopic::History));
}

#[test]
fn unrelated_undo_and_failed_rpc_do_not_overwrite_external_hardware_volumes() {
    use klang_protocol::{NodeInfo, Pan, SetPanParams};
    use klang_pw::{MockPipeWire, PipeWireBackend as _};

    let dir = tempfile::tempdir().unwrap();
    let store = klang_config::ConfigStore::new(dir.path());
    let pw = MockPipeWire::seeded_desktop();
    let headphones_id = pw.snapshot().unwrap().default_sink.unwrap();
    let mut engine = crate::KlangEngine::new(Box::new(pw), store);

    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    // Set hardware volume via mixer.set_gain (-6 dB), then change pan on comms.
    call(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        serde_json::to_value(SetGainParams {
            target: headphones_id.0.to_string(),
            gain_db: Decibels::new(-6.0).unwrap(),
        })
        .unwrap(),
    );
    call(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_PAN,
        serde_json::to_value(SetPanParams {
            target: "comms".to_owned(),
            pan: Pan::new(0.5).unwrap(),
        })
        .unwrap(),
    );

    // Failed RPC (nonexistent target) must not touch headphones volume.
    let bad = call(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_PAN,
        serde_json::to_value(SetPanParams {
            target: "nonexistent".to_owned(),
            pan: Pan::new(-0.5).unwrap(),
        })
        .unwrap(),
    );
    assert!(matches!(bad.response.outcome, RpcOutcome::Error(_)));

    // Undoing the pan change must leave headphones at -6 dB.
    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let hp = nodes.iter().find(|n| n.id.0 == headphones_id.0).unwrap();
    assert!((hp.gain_db.get() - (-6.0)).abs() < 1e-4);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "regression builds redo state, lowers undo_limit, and verifies both stack trims"
)]
fn config_update_undo_limit_trims_undo_and_redo_stacks() {
    use klang_protocol::{GlobalSettings, UpdateGlobalSettingsParams};

    let (_dir, mut engine) = test_engine();
    for id in ["one", "two", "three"] {
        call_ok::<serde_json::Value>(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_CREATE,
            serde_json::to_value(CreateVirtualParams {
                id: id.to_owned(),
                label: id.to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: None,
                dsp: Vec::new(),
            })
            .unwrap(),
        );
    }
    let entries: Vec<HistoryEntry> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(entries.len(), 3);

    let updated: GlobalSettings = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        serde_json::to_value(UpdateGlobalSettingsParams {
            undo_limit: Some(1),
            ..Default::default()
        })
        .unwrap(),
    );
    assert_eq!(updated.undo_limit, 1);
    let trimmed: Vec<HistoryEntry> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(trimmed.len(), 1);
    assert_eq!(trimmed[0].label, "Create virtual node \"three\"");

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let again = call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    assert!(matches!(
        again.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::NOTHING_TO_UNDO
    ));

    // Raise the limit, build two redo entries, then lower it again to trim redo.
    call_ok::<GlobalSettings>(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        serde_json::to_value(UpdateGlobalSettingsParams {
            undo_limit: Some(5),
            ..Default::default()
        })
        .unwrap(),
    );
    for id in ["four", "five"] {
        call_ok::<serde_json::Value>(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_CREATE,
            serde_json::to_value(CreateVirtualParams {
                id: id.to_owned(),
                label: id.to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: None,
                dsp: Vec::new(),
            })
            .unwrap(),
        );
    }
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 2 }).unwrap(),
    );
    let before: Vec<HistoryEntry> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(before.len(), 2);

    call_ok::<GlobalSettings>(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        serde_json::to_value(UpdateGlobalSettingsParams {
            undo_limit: Some(1),
            ..Default::default()
        })
        .unwrap(),
    );
    let after: Vec<HistoryEntry> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(after.len(), 1);
}
