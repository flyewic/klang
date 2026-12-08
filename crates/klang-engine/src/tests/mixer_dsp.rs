//! Integration tests for mixer controls, gain safety ceilings, and DSP chains.

use klang_protocol::{
    ClientSource, CreateVirtualParams, Decibels, DspEffectParams, DspSlot, NodeInfo,
    ReorderEffectsParams, Revision, RpcErrorCode, RpcOutcome, SetGainParams, TargetNodeParams,
    ToggleAction, ToggleTargetParams, UndoRedoParams, VirtualNodeKind, methods::method,
};

use super::{call, call_ok, test_engine};

#[test]
fn virtual_node_gain_safety_ceiling_and_unified_undo_redo() {
    let (_dir, mut engine) = test_engine();

    let out = call(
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
    assert!(matches!(out.response.outcome, RpcOutcome::Result(_)));
    assert_eq!(engine.revision(), Revision(1));

    let unsafe_gain = call(
        &mut engine,
        ClientSource::Agent,
        method::MIXER_SET_GAIN,
        serde_json::to_value(SetGainParams {
            target: "comms".to_owned(),
            gain_db: Decibels::new(15.0).unwrap(),
        })
        .unwrap(),
    );
    assert!(matches!(
        unsafe_gain.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let muted = call(
        &mut engine,
        ClientSource::Agent,
        method::MIXER_SET_MUTE,
        serde_json::to_value(ToggleTargetParams {
            target: "comms".to_owned(),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    );
    assert!(matches!(muted.response.outcome, RpcOutcome::Result(_)));

    let undone = call(
        &mut engine,
        ClientSource::Gui,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    assert!(matches!(undone.response.outcome, RpcOutcome::Result(_)));

    let redone = call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_REDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    assert!(matches!(redone.response.outcome, RpcOutcome::Result(_)));
}

#[test]
fn mixer_set_gain_and_mute_support_hardware_nodes_with_undo() {
    let (_dir, mut engine) = test_engine();
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let headphones_id = nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;

    let gained = call(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        serde_json::to_value(SetGainParams {
            target: headphones_id.to_string(),
            gain_db: Decibels::new(-6.0).unwrap(),
        })
        .unwrap(),
    );
    assert!(matches!(gained.response.outcome, RpcOutcome::Result(_)));

    let muted = call(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_MUTE,
        serde_json::to_value(ToggleTargetParams {
            target: headphones_id.to_string(),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    );
    assert!(matches!(muted.response.outcome, RpcOutcome::Result(_)));

    let nodes_after: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let hp = nodes_after.iter().find(|n| n.id == headphones_id).unwrap();
    assert!((hp.gain_db.get() - (-6.0)).abs() < 1e-4);
    assert!(hp.muted);

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 2 }).unwrap(),
    );
    let nodes_undone: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let hp_undone = nodes_undone.iter().find(|n| n.id == headphones_id).unwrap();
    assert!((hp_undone.gain_db.get() - 0.0).abs() < 1e-4);
    assert!(!hp_undone.muted);
}

#[test]
fn failed_dsp_reorder_does_not_corrupt_chain_state() {
    let (_dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "vocals".to_owned(),
            label: "Vocals".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: vec![
                DspEffectParams::Limiter {
                    ceiling_db: Decibels::new(-1.0).unwrap(),
                    release_ms: 40.0,
                },
                DspEffectParams::NoiseSuppression {
                    vad_threshold: 0.5,
                    mix: 1.0,
                },
            ],
        })
        .unwrap(),
    );

    let bad = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_REORDER,
        serde_json::to_value(ReorderEffectsParams {
            target: "vocals".to_owned(),
            slot_ids: vec!["slot-1".to_owned(), "slot-1".to_owned()],
        })
        .unwrap(),
    );
    assert!(matches!(bad.response.outcome, RpcOutcome::Error(_)));

    let chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::to_value(TargetNodeParams {
            target: "vocals".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].slot_id, "slot-1");
    assert_eq!(chain[1].slot_id, "slot-2");
}

#[test]
fn virtual_create_validates_slug_label_and_channels() {
    let (_dir, mut engine) = test_engine();

    for (id, label, channels) in [
        ("My Sink", "Valid", 2),
        ("", "Valid", 2),
        ("valid", "   ", 2),
        ("valid", "Valid", 0),
        ("valid", "Valid", 4),
    ] {
        let res = call(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_CREATE,
            serde_json::to_value(CreateVirtualParams {
                id: id.to_owned(),
                label: label.to_owned(),
                kind: VirtualNodeKind::Sink,
                channels,
                color: None,
                dsp: Vec::new(),
            })
            .unwrap(),
        );
        assert!(
            matches!(
                res.response.outcome,
                RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
            ),
            "expected INVALID_PARAMS for id={id:?}, label={label:?}, channels={channels}"
        );
    }
}
