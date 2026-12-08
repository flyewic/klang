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
