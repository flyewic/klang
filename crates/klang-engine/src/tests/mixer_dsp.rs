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
        ("valid", "Valid", 9),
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

    // Quad (4ch) virtual sink is supported.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "quad_bus".to_owned(),
            label: "Quad Bus".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 4,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
}

#[test]
fn autoeq_import_and_export_roundtrip() {
    use klang_protocol::ImportAutoEqParams;

    let (_dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "headphones".to_owned(),
            label: "Headphones".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    let autoeq_txt = "\
Preamp: -4.5 dB
Filter 1: ON LSC Fc 105 Hz Gain 4.0 dB Q 0.71
Filter 2: ON PK Fc 2500 Hz Gain -2.0 dB Q 1.50
";
    let imported: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_IMPORT_AUTOEQ,
        serde_json::to_value(ImportAutoEqParams {
            target: "headphones".to_owned(),
            contents: autoeq_txt.to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        imported.effect,
        DspEffectParams::ParametricEq { ref bands, .. } if bands.len() == 2
    ));

    let exported: String = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_EXPORT_AUTOEQ,
        serde_json::to_value(TargetNodeParams {
            target: "headphones".to_owned(),
        })
        .unwrap(),
    );
    assert!(exported.contains("Preamp: -4.50 dB"));
    assert!(exported.contains("Filter 1: ON LSC Fc 105.0 Hz Gain 4.00 dB"));
}

#[test]
fn dsp_presets_save_list_load_and_undo() {
    use klang_protocol::{ListPresetsParams, LoadPresetParams, SavePresetParams};

    let (_dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "headphones".to_owned(),
            label: "Headphones".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    let limiter = DspEffectParams::Limiter {
        ceiling_db: Decibels::new(-1.0).unwrap(),
        release_ms: 45.0,
    };
    let saved = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_SAVE,
        serde_json::to_value(SavePresetParams {
            effect: "limiter".to_owned(),
            name: "safe-broadcast".to_owned(),
            params: limiter.clone(),
        })
        .unwrap(),
    );
    assert!(matches!(saved.response.outcome, RpcOutcome::Result(_)));

    let listed: Vec<String> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_LIST,
        serde_json::to_value(ListPresetsParams {
            effect: Some("limiter".to_owned()),
        })
        .unwrap(),
    );
    assert_eq!(listed, vec!["safe-broadcast".to_owned()]);

    let loaded = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_LOAD,
        serde_json::to_value(LoadPresetParams {
            target: "headphones".to_owned(),
            effect: "limiter".to_owned(),
            name: "safe-broadcast".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(loaded.response.outcome, RpcOutcome::Result(_)));

    let chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::to_value(TargetNodeParams {
            target: "headphones".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].effect, limiter);

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let chain_after_undo: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::to_value(TargetNodeParams {
            target: "headphones".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(chain_after_undo.len(), 0);
}

#[test]
fn autoeq_enforces_ceiling_replaces_bypassed_eq_and_export_not_found() {
    use klang_protocol::{ImportAutoEqParams, SetBypassParams};

    let (_dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "hp".to_owned(),
            label: "HP".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    // Export with no EQ returns NOT_FOUND.
    let missing = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_EXPORT_AUTOEQ,
        serde_json::to_value(TargetNodeParams {
            target: "hp".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        missing.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::NOT_FOUND
    ));

    // Preamp above safety ceiling is rejected.
    let too_loud = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_IMPORT_AUTOEQ,
        serde_json::to_value(ImportAutoEqParams {
            target: "hp".to_owned(),
            contents: "Preamp: 30.0 dB\nFilter 1: ON PK Fc 100 Hz Gain 1 dB Q 1.0\n".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        too_loud.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    // Import, bypass, then re-import -> replaces in place and clears bypass.
    let first: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_IMPORT_AUTOEQ,
        serde_json::to_value(ImportAutoEqParams {
            target: "hp".to_owned(),
            contents: "Preamp: -1.0 dB\nFilter 1: ON PK Fc 100 Hz Gain 1 dB Q 1.0\n".to_owned(),
        })
        .unwrap(),
    );
    call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_SET_BYPASS,
        serde_json::to_value(SetBypassParams {
            target: "hp".to_owned(),
            slot_id: Some(first.slot_id.clone()),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    );
    let second: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_IMPORT_AUTOEQ,
        serde_json::to_value(ImportAutoEqParams {
            target: "hp".to_owned(),
            contents: "Preamp: -2.0 dB\nFilter 1: ON PK Fc 1.5 kHz Gain -3 dB Q 1.4\n".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(second.slot_id, first.slot_id);
    assert!(!second.bypassed);
}

#[test]
fn dsp_presets_reject_mismatch_nan_and_work_in_batch() {
    use klang_protocol::{
        BatchOperation, BatchParams, EventTopic, ListPresetsParams, LoadPresetParams,
        SavePresetParams,
    };

    let (dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "mic".to_owned(),
            label: "Mic".to_owned(),
            kind: VirtualNodeKind::Source,
            channels: 1,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    // Mismatched effect vs params discriminant rejected.
    let bad = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_SAVE,
        serde_json::to_value(SavePresetParams {
            effect: "compressor".to_owned(),
            name: "wrong".to_owned(),
            params: DspEffectParams::Limiter {
                ceiling_db: Decibels::new(-1.0).unwrap(),
                release_ms: 40.0,
            },
        })
        .unwrap(),
    );
    assert!(matches!(
        bad.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    // Valid save emits EventTopic::Dsp and appears in unfiltered list.
    let save_out = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_SAVE,
        serde_json::to_value(SavePresetParams {
            effect: "limiter".to_owned(),
            name: "clean".to_owned(),
            params: DspEffectParams::Limiter {
                ceiling_db: Decibels::new(-1.5).unwrap(),
                release_ms: 30.0,
            },
        })
        .unwrap(),
    );
    assert!(save_out.events.iter().any(|e| e.topic == EventTopic::Dsp));
    let all_presets: Vec<String> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_LIST,
        serde_json::to_value(ListPresetsParams { effect: None }).unwrap(),
    );
    assert_eq!(all_presets, vec!["limiter/clean".to_owned()]);

    // Hand-edited preset with NaN float is rejected on load.
    let bad_path = dir.path().join("presets/limiter/nan.toml");
    std::fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
    let bad_toml = "effect = \"limiter\"\n[params]\nceiling_db = -1.0\nrelease_ms = nan\n";
    std::fs::write(&bad_path, bad_toml).unwrap();
    let nan_res = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_LOAD,
        serde_json::to_value(LoadPresetParams {
            target: "mic".to_owned(),
            effect: "limiter".to_owned(),
            name: "nan".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        nan_res.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    // dsp.presets.load works inside history.batch.
    let batch_res = call(
        &mut engine,
        ClientSource::Agent,
        method::HISTORY_BATCH,
        serde_json::to_value(BatchParams {
            label: "load preset".to_owned(),
            expected_revision: None,
            operations: vec![BatchOperation {
                method: method::DSP_PRESETS_LOAD.to_owned(),
                params: serde_json::to_value(LoadPresetParams {
                    target: "mic".to_owned(),
                    effect: "limiter".to_owned(),
                    name: "clean".to_owned(),
                })
                .unwrap(),
            }],
        })
        .unwrap(),
    );
    assert!(matches!(batch_res.response.outcome, RpcOutcome::Result(_)));
}

#[derive(Debug)]
struct GainPluginProcessor {
    gain: f32,
}

impl klang_dsp::ExternalAudioProcessor for GainPluginProcessor {
    fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {}
    fn reset(&mut self) {}
    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        for s in left.iter_mut().chain(right.iter_mut()) {
            *s *= self.gain;
        }
        true
    }
    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if id == "gain" {
            self.gain = value;
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
struct MockPluginHost {
    instantiations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl klang_dsp::ExternalPluginHost for MockPluginHost {
    fn discover(&self) -> Vec<klang_dsp::ExternalPluginDescriptor> {
        vec![klang_dsp::ExternalPluginDescriptor {
            id: "com.klang.test.gain".to_owned(),
            name: "Test Gain".to_owned(),
            format: klang_dsp::ExternalPluginFormat::Clap,
            bundle_path: std::path::PathBuf::from("/usr/lib/clap/test-gain.clap"),
            vendor: Some("Klang".to_owned()),
            version: Some("1.0".to_owned()),
        }]
    }

    fn inspect_params(
        &self,
        format: klang_dsp::ExternalPluginFormat,
        plugin_id: &str,
    ) -> Result<Vec<klang_dsp::ExternalParamDescriptor>, klang_dsp::ExternalPluginError> {
        if format == klang_dsp::ExternalPluginFormat::Clap && plugin_id == "com.klang.test.gain" {
            Ok(vec![klang_dsp::ExternalParamDescriptor {
                id: "gain".to_owned(),
                name: "Gain".to_owned(),
                min: 0.0,
                max: 2.0,
                default: 1.0,
                current: 1.0,
                is_toggle: false,
                is_stepped: false,
                unit: None,
            }])
        } else {
            Err(klang_dsp::ExternalPluginError::NotFound(format!(
                "plugin not found: {plugin_id}"
            )))
        }
    }

    fn instantiate(
        &self,
        state: &klang_dsp::ExternalPluginState,
        _sample_rate_hz: f32,
        _max_block_size: usize,
    ) -> Result<Box<dyn klang_dsp::ExternalAudioProcessor>, klang_dsp::ExternalPluginError> {
        self.instantiations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let gain = state.parameters.get("gain").copied().unwrap_or(1.0);
        Ok(Box::new(GainPluginProcessor { gain }))
    }
}

#[test]
fn external_plugin_host_discovery_params_and_in_place_updates() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use klang_config::ConfigStore;
    use klang_protocol::{
        AddEffectParams, DspPluginFormat, DspPluginInfo, DspPluginParamInfo, UpdateEffectParams,
        VirtualNodeInfo,
    };
    use klang_pw::MockPipeWire;

    use crate::KlangEngine;

    let dir = tempfile::tempdir().unwrap();
    let instantiations = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(MockPluginHost {
        instantiations: Arc::clone(&instantiations),
    });
    let mut engine = KlangEngine::with_plugin_host(
        Box::new(MockPipeWire::seeded_desktop()),
        ConfigStore::new(dir.path()),
        host,
    );

    let listed: Vec<DspPluginInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PLUGINS_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "com.klang.test.gain");

    let params: Vec<DspPluginParamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PLUGINS_PARAMS,
        serde_json::json!({ "format": "clap", "plugin_id": "com.klang.test.gain" }),
    );
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].id, "gain");

    let created: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::json!({ "id": "fx", "label": "FX", "kind": "sink", "channels": 2 }),
    );
    let node_id = created.node_id.unwrap();

    let slot: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "fx".to_owned(),
            effect: DspEffectParams::External {
                plugin_id: "com.klang.test.gain".to_owned(),
                format: DspPluginFormat::Clap,
                parameters: BTreeMap::from([("gain".to_owned(), 0.5)]),
                state_blob_b64: None,
            },
            index: None,
        })
        .unwrap(),
    );
    assert_eq!(instantiations.load(Ordering::SeqCst), 1);

    let (mut left, mut right) = ([1.0_f32; 64], [1.0_f32; 64]);
    engine
        .pump_mock_audio(node_id, &mut left, &mut right)
        .unwrap();
    assert!(
        (left[63] - 0.5).abs() < 1e-4,
        "expected 0.5, got {}",
        left[63]
    );

    // Updating only the plugin parameter must happen in-place without re-instantiating.
    drop(call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_UPDATE_EFFECT,
        serde_json::to_value(UpdateEffectParams {
            target: "fx".to_owned(),
            slot_id: slot.slot_id,
            effect: DspEffectParams::External {
                plugin_id: "com.klang.test.gain".to_owned(),
                format: DspPluginFormat::Clap,
                parameters: BTreeMap::from([("gain".to_owned(), 0.25)]),
                state_blob_b64: None,
            },
        })
        .unwrap(),
    ));
    assert_eq!(instantiations.load(Ordering::SeqCst), 1);

    let (mut left2, mut right2) = ([1.0_f32; 64], [1.0_f32; 64]);
    engine
        .pump_mock_audio(node_id, &mut left2, &mut right2)
        .unwrap();
    assert!(
        (left2[63] - 0.25).abs() < 1e-4,
        "expected 0.25, got {}",
        left2[63]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies both in-place param updates and ReplaceSlot preserve sibling plugins"
)]
fn editing_builtin_eq_in_place_or_structurally_preserves_sibling_external_plugin() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use klang_config::ConfigStore;
    use klang_protocol::{
        AddEffectParams, DspPluginFormat, EqBand, EqFilterKind, UpdateEffectParams, VirtualNodeInfo,
    };
    use klang_pw::MockPipeWire;

    use crate::KlangEngine;

    let dir = tempfile::tempdir().unwrap();
    let instantiations = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(MockPluginHost {
        instantiations: Arc::clone(&instantiations),
    });
    let mut engine = KlangEngine::with_plugin_host(
        Box::new(MockPipeWire::seeded_desktop()),
        ConfigStore::new(dir.path()),
        host,
    );

    let vnode: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "mix".to_owned(),
            label: "Mix".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let node_id = vnode.node_id.unwrap();

    // Add an external plugin slot and a built-in parametric EQ slot.
    drop(call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "mix".to_owned(),
            effect: DspEffectParams::External {
                plugin_id: "com.klang.test.gain".to_owned(),
                format: DspPluginFormat::Clap,
                parameters: BTreeMap::from([("gain".to_owned(), 0.5)]),
                state_blob_b64: None,
            },
            index: None,
        })
        .unwrap(),
    ));
    let eq_slot: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "mix".to_owned(),
            effect: DspEffectParams::ParametricEq {
                preamp_db: Decibels::ZERO,
                bands: vec![EqBand {
                    enabled: true,
                    kind: EqFilterKind::Peaking,
                    freq_hz: 1_000.0,
                    gain_db: Decibels::ZERO,
                    q: 1.0,
                    channel: klang_protocol::EqChannel::Both,
                }],
            },
            index: None,
        })
        .unwrap(),
    );
    let before_edits = instantiations.load(Ordering::SeqCst);

    // 1. In-place parameter update on the EQ (preamp + band gain): sibling plugin not rebuilt.
    drop(call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_UPDATE_EFFECT,
        serde_json::to_value(UpdateEffectParams {
            target: "mix".to_owned(),
            slot_id: eq_slot.slot_id.clone(),
            effect: DspEffectParams::ParametricEq {
                preamp_db: Decibels::new(-6.0).unwrap(),
                bands: vec![EqBand {
                    enabled: true,
                    kind: EqFilterKind::Peaking,
                    freq_hz: 1_200.0,
                    gain_db: Decibels::new(-3.0).unwrap(),
                    q: 1.4,
                    channel: klang_protocol::EqChannel::Both,
                }],
            },
        })
        .unwrap(),
    ));
    assert_eq!(instantiations.load(Ordering::SeqCst), before_edits);

    // 2. Structural EQ edit (adding a second band): uses ReplaceSlot, sibling plugin still intact.
    drop(call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_UPDATE_EFFECT,
        serde_json::to_value(UpdateEffectParams {
            target: "mix".to_owned(),
            slot_id: eq_slot.slot_id,
            effect: DspEffectParams::ParametricEq {
                preamp_db: Decibels::new(-6.0).unwrap(),
                bands: vec![
                    EqBand {
                        enabled: true,
                        kind: EqFilterKind::Peaking,
                        freq_hz: 1_200.0,
                        gain_db: Decibels::new(-3.0).unwrap(),
                        q: 1.4,
                        channel: klang_protocol::EqChannel::Both,
                    },
                    EqBand {
                        enabled: true,
                        kind: EqFilterKind::HighShelf,
                        freq_hz: 8_000.0,
                        gain_db: Decibels::new(2.0).unwrap(),
                        q: 0.71,
                        channel: klang_protocol::EqChannel::Both,
                    },
                ],
            },
        })
        .unwrap(),
    ));
    assert_eq!(instantiations.load(Ordering::SeqCst), before_edits);

    // Audio still processes cleanly through both slots.
    let (mut left, mut right) = ([1.0_f32; 64], [1.0_f32; 64]);
    engine
        .pump_mock_audio(node_id, &mut left, &mut right)
        .unwrap();
    assert!(left[63].is_finite());
    assert!(left[63] > 0.1 && left[63] < 0.45);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end RT verification of pan, mono, and solo across two virtual sinks"
)]
fn mixer_pan_mono_and_solo_apply_in_rt_dsp() {
    use klang_protocol::{Pan, SetPanParams, ToggleAction, ToggleTargetParams, VirtualNodeInfo};

    let (_dir, mut engine) = test_engine();
    let v1: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "a".to_owned(),
            label: "A".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let v2: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "b".to_owned(),
            label: "B".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let n1 = v1.node_id.unwrap();
    let n2 = v2.node_id.unwrap();

    // Pan hard right (+1.0): left channel attenuates toward 0, right stays at 1.0.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_PAN,
        serde_json::to_value(SetPanParams {
            target: "a".to_owned(),
            pan: Pan::new(1.0).unwrap(),
        })
        .unwrap(),
    );
    let (mut l, mut r) = ([1.0_f32; 2048], [1.0_f32; 2048]);
    engine.pump_mock_audio(n1, &mut l, &mut r).unwrap();
    assert!(
        l[2047] < 0.01,
        "hard-right pan should mute left: {}",
        l[2047]
    );
    assert!(
        (r[2047] - 1.0).abs() < 0.01,
        "right should stay ~1.0: {}",
        r[2047]
    );

    // Reset pan to center, enable mono: asymmetric (1.0, 0.0) sums to (0.5, 0.5).
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_PAN,
        serde_json::to_value(SetPanParams {
            target: "a".to_owned(),
            pan: Pan::CENTER,
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_MONO,
        serde_json::to_value(ToggleTargetParams {
            target: "a".to_owned(),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    );
    let (mut ml, mut mr) = ([1.0_f32; 2048], [0.0_f32; 2048]);
    engine.pump_mock_audio(n1, &mut ml, &mut mr).unwrap();
    assert!(
        (ml[2047] - 0.5).abs() < 0.01,
        "mono L expected ~0.5, got {}",
        ml[2047]
    );
    assert!(
        (mr[2047] - 0.5).abs() < 0.01,
        "mono R expected ~0.5, got {}",
        mr[2047]
    );

    // Solo "a": "a" stays audible, sibling sink "b" is silenced.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_SOLO,
        serde_json::to_value(ToggleTargetParams {
            target: "a".to_owned(),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    );
    let (mut bl, mut br) = ([1.0_f32; 2048], [1.0_f32; 2048]);
    engine.pump_mock_audio(n2, &mut bl, &mut br).unwrap();
    assert!(
        bl[2047] < 0.01,
        "non-soloed sink should be silenced: {}",
        bl[2047]
    );
    let (mut al, mut ar) = ([1.0_f32; 2048], [1.0_f32; 2048]);
    engine.pump_mock_audio(n1, &mut al, &mut ar).unwrap();
    assert!(
        al[2047] > 0.99,
        "soloed sink should remain audible: {}",
        al[2047]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end save, list, load, undo, and delete test for whole-chain DSP presets"
)]
fn dsp_chain_presets_save_list_load_undo_and_delete() {
    use klang_protocol::{
        AddEffectParams, ChainPresetNameParams, ChainPresetSummary, LoadChainPresetParams,
        SaveChainPresetParams, VirtualNodeInfo,
    };

    let (_dir, mut engine) = test_engine();
    drop(call_ok::<VirtualNodeInfo>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "a".to_owned(),
            label: "A".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    ));
    drop(call_ok::<VirtualNodeInfo>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "b".to_owned(),
            label: "B".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    ));
    drop(call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "a".to_owned(),
            effect: DspEffectParams::Limiter {
                ceiling_db: Decibels::new(-3.0).unwrap(),
                release_ms: 50.0,
            },
            index: None,
        })
        .unwrap(),
    ));

    let saved: ChainPresetSummary = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_CHAINS_SAVE,
        serde_json::to_value(SaveChainPresetParams {
            target: "a".to_owned(),
            name: "headphone-gaming".to_owned(),
            description: Some("Low-latency limiter".to_owned()),
        })
        .unwrap(),
    );
    assert_eq!(saved.name, "headphone-gaming");
    assert_eq!(saved.slot_count, 1);

    let listed: Vec<ChainPresetSummary> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_CHAINS_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(listed, vec![saved]);

    // Load chain preset onto node "b", then undo.
    let loaded: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_CHAINS_LOAD,
        serde_json::to_value(LoadChainPresetParams {
            target: "b".to_owned(),
            name: "headphone-gaming".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(loaded.len(), 1);
    let b_chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::json!({ "target": "b" }),
    );
    assert_eq!(b_chain.len(), 1);

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let b_after_undo: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::json!({ "target": "b" }),
    );
    assert_eq!(b_after_undo, []);

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_CHAINS_DELETE,
        serde_json::to_value(ChainPresetNameParams {
            name: "headphone-gaming".to_owned(),
        })
        .unwrap(),
    );
    let listed_after: Vec<ChainPresetSummary> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_CHAINS_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(listed_after, []);
}

#[test]
fn dsp_ab_store_swap_clear_and_undo() {
    use klang_protocol::{AddEffectParams, TargetNodeParams};

    let (_dir, mut engine) = test_engine();
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "ab_node".to_owned(),
            label: "A/B Node".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    // Add effect A (limiter), store A/B snapshot, then add effect B (loudness).
    call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "ab_node".to_owned(),
            index: None,
            effect: DspEffectParams::Limiter {
                ceiling_db: Decibels::new(-1.0).unwrap(),
                release_ms: 40.0,
            },
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_STORE,
        serde_json::to_value(TargetNodeParams {
            target: "ab_node".to_owned(),
        })
        .unwrap(),
    );
    call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "ab_node".to_owned(),
            index: None,
            effect: DspEffectParams::Loudness {
                target_lufs: -16.0,
                max_boost_db: 9.0,
            },
        })
        .unwrap(),
    );

    // Swap switches active chain from 2 slots back to 1 slot.
    let swapped: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_SWAP,
        serde_json::to_value(TargetNodeParams {
            target: "ab_node".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(swapped.len(), 1);

    // Second swap toggles back to 2 slots.
    let swapped_back: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_SWAP,
        serde_json::to_value(TargetNodeParams {
            target: "ab_node".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(swapped_back.len(), 2);

    // Clear removes snapshot, subsequent swap returns NOT_FOUND.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_CLEAR,
        serde_json::to_value(TargetNodeParams {
            target: "ab_node".to_owned(),
        })
        .unwrap(),
    );
    let missing = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_SWAP,
        serde_json::to_value(TargetNodeParams {
            target: "ab_node".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        missing.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::NOT_FOUND
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers gain ceiling enforcement across all DSP mutation RPC entry points"
)]
fn dsp_mutation_entry_points_enforce_param_eq_preamp_gain_ceiling() {
    use klang_config::{ChainPresetConfig, ConfigStore, DspSlotConfig, EffectPresetConfig};
    use klang_protocol::{AddEffectParams, LoadChainPresetParams, LoadPresetParams};

    let (dir, mut engine) = test_engine();
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "hp".to_owned(),
            label: "HP".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let hot_eq = DspEffectParams::ParametricEq {
        preamp_db: Decibels::new(20.0).unwrap(),
        bands: Vec::new(),
    };
    let safe_eq = DspEffectParams::ParametricEq {
        preamp_db: Decibels::ZERO,
        bands: Vec::new(),
    };

    let add_hot = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "hp".to_owned(),
            effect: hot_eq.clone(),
            index: None,
        })
        .unwrap(),
    );
    assert!(matches!(
        add_hot.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let slot: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "hp".to_owned(),
            effect: safe_eq,
            index: None,
        })
        .unwrap(),
    );

    let update_hot = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_UPDATE_EFFECT,
        serde_json::to_value(klang_protocol::UpdateEffectParams {
            target: "hp".to_owned(),
            slot_id: slot.slot_id,
            effect: hot_eq.clone(),
        })
        .unwrap(),
    );
    assert!(matches!(
        update_hot.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let save_hot = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_SAVE,
        serde_json::to_value(klang_protocol::SavePresetParams {
            effect: "parametric_eq".to_owned(),
            name: "hot".to_owned(),
            params: hot_eq.clone(),
        })
        .unwrap(),
    );
    assert!(matches!(
        save_hot.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let hot_params: toml::Table = toml::from_str("preamp_db = 20.0\nbands = []\n").unwrap();
    let store = ConfigStore::new(dir.path());
    store
        .save_preset(
            "parametric_eq",
            "manual-hot",
            &EffectPresetConfig {
                effect: "parametric_eq".to_owned(),
                description: None,
                params: hot_params.clone(),
            },
        )
        .unwrap();
    let load_preset_hot = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_PRESETS_LOAD,
        serde_json::to_value(LoadPresetParams {
            target: "hp".to_owned(),
            effect: "parametric_eq".to_owned(),
            name: "manual-hot".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        load_preset_hot.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    store
        .save_chain_preset(
            "manual-hot",
            &ChainPresetConfig {
                description: None,
                slots: vec![DspSlotConfig {
                    slot_id: "hot".to_owned(),
                    effect: "parametric_eq".to_owned(),
                    bypassed: false,
                    params: hot_params,
                }],
            },
        )
        .unwrap();
    let load_chain_hot = call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_CHAINS_LOAD,
        serde_json::to_value(LoadChainPresetParams {
            target: "hp".to_owned(),
            name: "manual-hot".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        load_chain_hot.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let device_hot = call(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        serde_json::json!({
            "alias": "hp-dev",
            "node_name": "alsa_output.usb-headphones",
            "dsp_chain": [{
                "slot_id": "hot",
                "bypassed": false,
                "effect": hot_eq,
            }],
        }),
    );
    assert!(matches!(
        device_hot.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));

    let chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::to_value(TargetNodeParams {
            target: "hp".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(chain.len(), 1);
    let DspEffectParams::ParametricEq { preamp_db, .. } = &chain[0].effect else {
        panic!("expected EQ slot");
    };
    assert_eq!(*preamp_db, Decibels::ZERO);
}

#[test]
fn virtual_node_labels_are_capped_on_create_and_update() {
    use klang_protocol::UpdateVirtualParams;

    let (_dir, mut engine) = test_engine();
    let oversized = "x".repeat(300);
    let rejected_create = call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "evil".to_owned(),
            label: oversized.clone(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    assert!(matches!(
        rejected_create.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "safe".to_owned(),
            label: "Safe".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let rejected_update = call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_UPDATE,
        serde_json::to_value(UpdateVirtualParams {
            id: "safe".to_owned(),
            label: Some(oversized),
            color: None,
            position: None,
        })
        .unwrap(),
    );
    assert!(matches!(
        rejected_update.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));
    let nodes: Vec<klang_protocol::VirtualNodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(nodes[0].label, "Safe");
}
