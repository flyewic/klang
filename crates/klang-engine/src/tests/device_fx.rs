//! Integration tests for device FX: inline DSP chains on hardware sinks and sources.

use klang_config::ConfigStore;
use klang_protocol::{
    ClientSource, Decibels, DspEffectParams, DspSlot, NodeId, NodeInfo, RpcErrorCode, RpcOutcome,
    TargetNodeParams, UndoRedoParams, methods::method,
};
use klang_pw::MockPipeWire;

use super::{call, call_ok, test_engine};
use crate::KlangEngine;

const HEADPHONES: &str = "alsa_output.usb-headphones";

fn limiter(ceiling_db: f32) -> DspEffectParams {
    DspEffectParams::Limiter {
        ceiling_db: Decibels::new(ceiling_db).unwrap(),
        release_ms: 50.0,
    }
}

fn add_effect(engine: &mut KlangEngine, target: &str, effect: &DspEffectParams) -> DspSlot {
    call_ok(
        engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::json!({ "target": target, "effect": effect }),
    )
}

fn node(engine: &mut KlangEngine, name: &str) -> NodeInfo {
    let nodes: Vec<NodeInfo> = call_ok(
        engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    nodes.into_iter().find(|n| n.name == name).unwrap()
}

/// Peak of a full-scale-ish 1 kHz block after it passes through `node_id`'s processor.
fn processed_peak(engine: &mut KlangEngine, node_id: NodeId) -> f32 {
    let mut peak = 0.0_f32;
    for _ in 0..40 {
        let mut left: Vec<f32> = (0..256_u16)
            .map(|i| 0.5 * (f32::from(i) * std::f32::consts::TAU / 48.0).sin())
            .collect();
        let mut right = left.clone();
        engine
            .pump_mock_audio(node_id, &mut left, &mut right)
            .unwrap();
        peak = left.iter().fold(0.0_f32, |acc, s| acc.max(s.abs()));
    }
    peak
}

#[test]
fn device_chain_processes_audio_and_shows_on_node() {
    let (_dir, mut engine) = test_engine();
    let hp = node(&mut engine, HEADPHONES);
    assert_eq!(hp.dsp_chain.len(), 0);
    assert!(
        processed_peak(&mut engine, hp.id) > 0.45,
        "bare device passes audio through"
    );

    let slot = add_effect(&mut engine, HEADPHONES, &limiter(-20.0));

    let hp_fx = node(&mut engine, HEADPHONES);
    assert_eq!(hp_fx.dsp_chain, vec![slot.clone()]);
    let peak = processed_peak(&mut engine, hp.id);
    assert!(
        peak < 0.12,
        "limiter on the device caps the level, got {peak}"
    );

    // Numeric IDs resolve to the same device chain.
    let chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::to_value(TargetNodeParams {
            target: hp.id.to_string(),
        })
        .unwrap(),
    );
    assert_eq!(chain, vec![slot]);
}

#[test]
fn device_chain_undo_detaches_and_removing_last_effect_clears_entry() {
    let (_dir, mut engine) = test_engine();
    let hp = node(&mut engine, HEADPHONES);
    let slot = add_effect(&mut engine, HEADPHONES, &limiter(-20.0));

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    assert_eq!(node(&mut engine, HEADPHONES).dsp_chain.len(), 0);
    assert!(
        processed_peak(&mut engine, hp.id) > 0.45,
        "undo removes the insert"
    );

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_REDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    assert_eq!(node(&mut engine, HEADPHONES).dsp_chain.len(), 1);

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_REMOVE_EFFECT,
        serde_json::json!({ "target": HEADPHONES, "slot_id": slot.slot_id }),
    );
    assert!(
        engine.state.device_chains.is_empty(),
        "empty chains are pruned"
    );
    assert!(processed_peak(&mut engine, hp.id) > 0.45);
}

#[test]
fn device_chain_rejects_streams_and_unknown_targets() {
    let (_dir, mut engine) = test_engine();
    let stream = engine
        .backend
        .snapshot()
        .unwrap()
        .nodes
        .iter()
        .find(|n| n.binary.as_deref() == Some("Discord"))
        .map(|n| n.id.0.to_string())
        .unwrap();
    for target in [stream.as_str(), "no-such-device"] {
        let out = call(
            &mut engine,
            ClientSource::Cli,
            method::DSP_ADD_EFFECT,
            serde_json::json!({ "target": target, "effect": limiter(-6.0) }),
        );
        let RpcOutcome::Error(err) = out.response.outcome else {
            panic!("expected error for {target:?}");
        };
        assert_eq!(err.code, RpcErrorCode::NOT_FOUND);
    }
    assert!(engine.state.device_chains.is_empty());
}

#[test]
fn device_chain_persists_in_profiles() {
    let (dir, mut engine) = test_engine();
    add_effect(&mut engine, HEADPHONES, &limiter(-12.0));
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::json!({ "name": "fx" }),
    );
    let saved = ConfigStore::new(dir.path()).load_profile("fx").unwrap();
    assert_eq!(saved.device_fx.len(), 1);
    assert_eq!(saved.device_fx.first().unwrap().node_name, HEADPHONES);

    // A fresh daemon loading the profile re-attaches the device chain.
    let mut fresh = KlangEngine::with_startup_profile(
        Box::new(MockPipeWire::seeded_desktop()),
        ConfigStore::new(dir.path()),
        Some("fx"),
    )
    .unwrap();
    let hp = node(&mut fresh, HEADPHONES);
    assert_eq!(hp.dsp_chain.len(), 1);
    assert!(processed_peak(&mut fresh, hp.id) < 0.3);
}

#[test]
fn devices_toml_chain_supports_bypass_remove_empty_override_undo_and_profile_save() {
    let (dir, mut engine) = test_engine();
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        serde_json::json!({
            "alias": "hp",
            "node_name": HEADPHONES,
            "dsp_chain": [{
                "slot_id": "hp-lim",
                "bypassed": false,
                "effect": limiter(-12.0),
            }],
        }),
    );

    let hp_initial = node(&mut engine, HEADPHONES);
    assert_eq!(hp_initial.dsp_chain.len(), 1);
    assert!(!hp_initial.dsp_chain[0].bypassed);
    assert!(processed_peak(&mut engine, hp_initial.id) < 0.3);

    // Bypassing a devices.toml chain seeds it into state via copy-on-write.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_SET_BYPASS,
        serde_json::json!({
            "target": HEADPHONES,
            "slot_id": "hp-lim",
            "action": "enable",
        }),
    );
    let hp_bypassed = node(&mut engine, HEADPHONES);
    assert_eq!(hp_bypassed.dsp_chain.len(), 1);
    assert!(hp_bypassed.dsp_chain[0].bypassed);
    assert!(processed_peak(&mut engine, hp_bypassed.id) > 0.45);

    // Removing the last slot keeps an explicit empty override rather than resurrecting devices.toml.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_REMOVE_EFFECT,
        serde_json::json!({
            "target": HEADPHONES,
            "slot_id": "hp-lim",
        }),
    );
    assert_eq!(node(&mut engine, HEADPHONES).dsp_chain, []);
    assert!(processed_peak(&mut engine, hp_initial.id) > 0.45);

    // The explicit empty override survives profile save and reload.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::json!({ "name": "dry" }),
    );
    let mut fresh = KlangEngine::with_startup_profile(
        Box::new(MockPipeWire::seeded_desktop()),
        ConfigStore::new(dir.path()),
        Some("dry"),
    )
    .unwrap();
    assert_eq!(node(&mut fresh, HEADPHONES).dsp_chain, []);

    // Undo restores the bypassed slot; undoing again restores the active devices.toml chain.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let hp_undo_one = node(&mut engine, HEADPHONES);
    assert_eq!(hp_undo_one.dsp_chain.len(), 1);
    assert!(hp_undo_one.dsp_chain[0].bypassed);

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let hp_undo_two = node(&mut engine, HEADPHONES);
    assert_eq!(hp_undo_two.dsp_chain.len(), 1);
    assert!(!hp_undo_two.dsp_chain[0].bypassed);
    assert!(processed_peak(&mut engine, hp_undo_two.id) < 0.3);
}

#[test]
fn passive_telemetry_tap_meters_hardware_without_device_fx() {
    let (_dir, mut engine) = test_engine();
    // Reconcile attaches passive telemetry taps to un-FX'd hardware sinks/sources.
    engine.reconcile_streams().unwrap();

    let hp = node(&mut engine, HEADPHONES);
    assert_eq!(hp.dsp_chain, []);

    // Pump audio through the hardware sink: passive tap observes it without altering samples.
    let mut left = [0.5_f32; 256];
    let mut right = [0.5_f32; 256];
    engine
        .pump_mock_audio(hp.id, &mut left, &mut right)
        .unwrap();
    assert!((left[0] - 0.5).abs() < 1e-6);

    let frame = engine.telemetry_hub().sample_frame(1, None);
    let rec = frame
        .meters
        .iter()
        .find(|m| m.node_id == hp.id)
        .expect("passive tap should register hardware sink telemetry");
    assert!(
        rec.peak_l_db > -10.0,
        "expected ~-6 dBFS peak, got {} dB",
        rec.peak_l_db
    );
}
