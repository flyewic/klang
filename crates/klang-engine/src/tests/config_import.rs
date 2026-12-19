//! Headless integration tests for `config.*` settings import/export, AutoEQ, and EasyEffects migration.

use std::fs;

use klang_config::{ConfigStore, GlobalConfig, SettingsBundle};
use klang_protocol::{
    AddEffectParams, ClientSource, CreateVirtualParams, Decibels, DeviceBindingInfo,
    DiscoverEasyEffectsParams, DspEffectParams, DspSlot, EasyEffectsDirection,
    EasyEffectsDiscoveryResult, EventTopic, GlobalSettings, ImportAutoEqParams,
    ImportEasyEffectsPresetParams, ImportEasyEffectsPresetResult, ImportProfileParams,
    MigrateEasyEffectsParams, MigrateEasyEffectsResult, NodeInfo, ProfileNameParams,
    ProfileSummary, RpcErrorCode, RpcOutcome, SetDeviceBindingParams, SetGainParams, SetSendParams,
    SettingsExportResult, SettingsImportMode, SettingsImportParams, SettingsImportResult,
    TargetNodeParams, ToggleAction, UndoRedoParams, UpdateGlobalSettingsParams, VirtualNodeInfo,
    VirtualNodeKind, methods::method,
};
use serde_json::{Value, json};

use super::{call, call_ok, test_engine};

const SAMPLE_EE_OUTPUT: &str = r#"{
    "output": {
        "plugins_order": ["equalizer#0", "compressor#0", "convolver#0", "limiter#0"],
        "equalizer#0": {
            "bypass": false,
            "input-gain": -3.0,
            "output-gain": 0.0,
            "split-channels": false,
            "left": {
                "band0": { "type": "Lo-shelf", "frequency": 100.0, "gain": 4.0, "q": 0.71, "mute": false, "solo": false },
                "band1": { "type": "Bell", "frequency": 3000.0, "gain": -2.0, "q": 1.5, "mute": false, "solo": false }
            }
        },
        "compressor#0": { "bypass": false, "threshold": -18.0, "ratio": 3.0, "knee": -6.0, "attack": 10.0, "release": 100.0, "makeup": 1.5 },
        "convolver#0": { "bypass": false },
        "limiter#0": { "bypass": false, "threshold": -1.0, "release": 50.0 }
    }
}"#;

#[test]
fn settings_bundle_and_profile_export_import_roundtrip() {
    let (_dir_a, mut engine_a) = test_engine();
    let _res: Value = call_ok(
        &mut engine_a,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let _saved: Value = call_ok(
        &mut engine_a,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        json!(ProfileNameParams {
            name: "streaming".to_owned()
        }),
    );

    let exported: SettingsExportResult = call_ok(
        &mut engine_a,
        ClientSource::Cli,
        method::CONFIG_EXPORT,
        Value::Null,
    );
    assert!(exported.toml.contains("streaming"));

    let profile_toml: String = call_ok(
        &mut engine_a,
        ClientSource::Cli,
        method::CONFIG_EXPORT_PROFILE,
        json!(ProfileNameParams {
            name: "streaming".to_owned()
        }),
    );

    let (_dir_b, mut engine_b) = test_engine();
    let imported: SettingsImportResult = call_ok(
        &mut engine_b,
        ClientSource::Cli,
        method::CONFIG_IMPORT,
        json!(SettingsImportParams {
            toml: exported.toml,
            mode: SettingsImportMode::Merge,
            reload_active_profile: true,
        }),
    );
    assert_eq!(imported.profiles_imported, vec!["streaming"]);

    let summary: ProfileSummary = call_ok(
        &mut engine_b,
        ClientSource::Cli,
        method::CONFIG_IMPORT_PROFILE,
        json!(ImportProfileParams {
            name: "imported-copy".to_owned(),
            toml: profile_toml,
            load: true,
        }),
    );
    assert_eq!(summary.name, "imported-copy");
    assert!(summary.active);
}

#[test]
fn easyeffects_preset_import_is_undoable_and_directory_migration_maps_device_fx() {
    let (_dir, mut engine) = test_engine();
    let _res: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "music".to_owned(),
            label: "Music".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );

    let res: ImportEasyEffectsPresetResult = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_IMPORT_PRESET,
        json!(ImportEasyEffectsPresetParams {
            contents: SAMPLE_EE_OUTPUT.to_owned(),
            direction: None,
            target: Some("music".to_owned()),
            save_presets_prefix: Some("hd650".to_owned()),
            replace_chain: true,
        }),
    );
    assert_eq!(res.direction, EasyEffectsDirection::Output);
    assert_eq!(res.slots.len(), 3);
    assert_eq!(res.skipped_plugins.len(), 1);
    assert_eq!(res.saved_presets.len(), 3);

    let chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        json!(TargetNodeParams {
            target: "music".to_owned()
        }),
    );
    assert_eq!(chain.len(), 3);

    // Undo reverts the imported DSP chain cleanly.
    let _undone: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        json!(UndoRedoParams { count: 1 }),
    );
    let after_undo: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        json!(TargetNodeParams {
            target: "music".to_owned()
        }),
    );
    assert_eq!(after_undo.len(), 0);

    // Full directory discovery + migration with autoload -> device_fx.
    let ee_dir = tempfile::tempdir().unwrap();
    let ee_root = ee_dir.path().join("easyeffects");
    fs::create_dir_all(ee_root.join("output")).unwrap();
    fs::create_dir_all(ee_root.join("autoload/output")).unwrap();
    fs::write(ee_root.join("output/HD 650.json"), SAMPLE_EE_OUTPUT).unwrap();
    fs::write(
        ee_root.join("autoload/output/alsa_output.usb-dac.json"),
        r#"{"device":"alsa_output.usb-dac","preset-name":"HD 650"}"#,
    )
    .unwrap();
    engine.set_easyeffects_roots_for_test(vec![ee_dir.path().to_path_buf()]);

    let disc: EasyEffectsDiscoveryResult = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_DISCOVER,
        json!({ "path": ee_root.display().to_string() }),
    );
    assert_eq!(disc.presets.len(), 1);
    assert_eq!(disc.autoloads.len(), 1);

    let migrated: MigrateEasyEffectsResult = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_MIGRATE,
        json!(MigrateEasyEffectsParams {
            path: Some(ee_root.display().to_string()),
            profile_name: Some("from-ee".to_owned()),
            save_presets: true,
            load_profile: false,
        }),
    );
    assert!(migrated.profile_saved);
    assert_eq!(migrated.mapped_devices, vec!["alsa_output.usb-dac"]);
    assert_eq!(migrated.saved_presets.len(), 3);
}

#[test]
fn easyeffects_rejects_paths_outside_standard_roots_and_non_directories() {
    let (dir, mut engine) = test_engine();
    let allowed_root = dir.path().join("ee-allowed");
    fs::create_dir_all(&allowed_root).unwrap();
    engine.set_easyeffects_roots_for_test(vec![allowed_root.clone()]);

    let outside = tempfile::tempdir().unwrap();
    let outside_ee = outside.path().join("easyeffects");
    fs::create_dir_all(&outside_ee).unwrap();
    let rejected = call(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_DISCOVER,
        json!(DiscoverEasyEffectsParams {
            path: Some(outside_ee.display().to_string()),
        }),
    );
    assert!(matches!(
        rejected.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));
    let rejected_migrate = call(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_MIGRATE,
        json!(MigrateEasyEffectsParams {
            path: Some(outside_ee.display().to_string()),
            profile_name: Some("ee".to_owned()),
            save_presets: false,
            load_profile: false,
        }),
    );
    assert!(matches!(
        rejected_migrate.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    let not_dir = allowed_root.join("preset.json");
    fs::write(&not_dir, "{}").unwrap();
    let rejected_file = call(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_DISCOVER,
        json!(DiscoverEasyEffectsParams {
            path: Some(not_dir.display().to_string()),
        }),
    );
    assert!(matches!(
        rejected_file.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    let ok_inside: EasyEffectsDiscoveryResult = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_DISCOVER,
        json!(DiscoverEasyEffectsParams {
            path: Some(allowed_root.display().to_string()),
        }),
    );
    assert_eq!(ok_inside.presets, []);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end gain ceiling clamp across mixer, sends, DSP, devices, and autosave"
)]
fn config_update_lowered_ceiling_clamps_state_and_persists_dirty_profile() {
    let (dir, mut engine) = test_engine();
    let _created: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "mix".to_owned(),
            label: "Mix".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let _dest: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "dest".to_owned(),
            label: "Dest".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let eq = DspEffectParams::ParametricEq {
        preamp_db: Decibels::new(10.0).unwrap(),
        bands: Vec::new(),
    };
    call_ok::<DspSlot>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        json!(AddEffectParams {
            target: "mix".to_owned(),
            effect: eq.clone(),
            index: None,
        }),
    );
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        json!(SetGainParams {
            target: "mix".to_owned(),
            gain_db: Decibels::new(10.0).unwrap(),
        }),
    );
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_SEND,
        json!(SetSendParams {
            source: "mix".to_owned(),
            destination: "dest".to_owned(),
            action: ToggleAction::Enable,
            gain_db: Some(Decibels::new(10.0).unwrap()),
        }),
    );
    let initial_nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    let headphones = initial_nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap();
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        json!(SetGainParams {
            target: headphones.id.0.to_string(),
            gain_db: Decibels::new(10.0).unwrap(),
        }),
    );
    call_ok::<DeviceBindingInfo>(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "hp".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: Some("alsa_output.usb-headphones".to_owned()),
            device_serial: None,
            bluetooth_address: None,
            description: None,
            fallback: Vec::new(),
            dsp_chain: Some(vec![DspSlot {
                slot_id: "hp-eq".to_owned(),
                bypassed: false,
                effect: eq,
            }]),
        }),
    );
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_STORE,
        json!(TargetNodeParams {
            target: "mix".to_owned(),
        }),
    );
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        json!(ProfileNameParams {
            name: "studio".to_owned(),
        }),
    );

    let rev_before = engine.revision();
    let update_out = call(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        json!(UpdateGlobalSettingsParams {
            max_gain_db: Some(6.0),
            ..Default::default()
        }),
    );
    let RpcOutcome::Result(update_value) = update_out.response.outcome else {
        panic!("expected config update success");
    };
    let updated: GlobalSettings = serde_json::from_value(update_value).unwrap();
    assert_eq!(updated.max_gain_db, 6.0);
    assert!(engine.revision() > rev_before);
    let topics: Vec<EventTopic> = update_out.events.iter().map(|e| e.topic).collect();
    assert!(topics.contains(&EventTopic::Status));
    assert!(topics.contains(&EventTopic::Mixer));
    assert!(topics.contains(&EventTopic::Dsp));

    let virtual_nodes: Vec<VirtualNodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        Value::Null,
    );
    let mix = virtual_nodes.iter().find(|n| n.id == "mix").unwrap();
    assert!((mix.gain_db.get() - 6.0).abs() < 1e-4);
    assert!(
        (mix.sends.get("dest").unwrap().get() - 6.0).abs() < 1e-4,
        "send gain should be clamped"
    );
    let DspEffectParams::ParametricEq {
        preamp_db: mix_preamp,
        ..
    } = &mix.dsp_chain[0].effect
    else {
        panic!("expected EQ");
    };
    assert!((mix_preamp.get() - 6.0).abs() < 1e-4);

    let headphones_after = {
        let after_nodes: Vec<NodeInfo> = call_ok(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_LIST_NODES,
            Value::Null,
        );
        after_nodes
            .into_iter()
            .find(|n| n.name == "alsa_output.usb-headphones")
            .unwrap()
    };
    assert!((headphones_after.gain_db.get() - 6.0).abs() < 1e-4);
    let DspEffectParams::ParametricEq {
        preamp_db: hp_preamp,
        ..
    } = &headphones_after.dsp_chain[0].effect
    else {
        panic!("expected device EQ");
    };
    assert!((hp_preamp.get() - 6.0).abs() < 1e-4);

    let bindings: Vec<DeviceBindingInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_LIST,
        Value::Null,
    );
    let DspEffectParams::ParametricEq {
        preamp_db: binding_preamp,
        ..
    } = &bindings[0].dsp_chain[0].effect
    else {
        panic!("expected binding EQ");
    };
    assert!((binding_preamp.get() - 6.0).abs() < 1e-4);

    // Stored A/B chains are clamped too.
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_AB_SWAP,
        json!(TargetNodeParams {
            target: "mix".to_owned(),
        }),
    );
    let swapped: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        json!(TargetNodeParams {
            target: "mix".to_owned(),
        }),
    );
    let DspEffectParams::ParametricEq {
        preamp_db: swapped_preamp,
        ..
    } = &swapped[0].effect
    else {
        panic!("expected swapped EQ");
    };
    assert!((swapped_preamp.get() - 6.0).abs() < 1e-4);

    // Lowering the ceiling dirtied the active profile, so autosave persists clamped gains.
    engine.flush_autosave();
    let persisted = ConfigStore::new(dir.path()).load_profile("studio").unwrap();
    let persisted_mix = persisted
        .virtual_nodes
        .iter()
        .find(|n| n.id == "mix")
        .unwrap();
    assert!((persisted_mix.gain_db - 6.0).abs() < 1e-4);
    assert!((persisted_mix.sends["dest"] - 6.0).abs() < 1e-4);
    let toml_slot = &persisted_mix.dsp_chain[0];
    assert!(toml_slot.params["preamp_db"].as_float().unwrap() <= 6.001);
}

#[test]
fn config_import_lowered_ceiling_clamps_live_state_and_reloaded_profile() {
    let (dir, mut engine) = test_engine();
    call_ok::<VirtualNodeInfo>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "mix".to_owned(),
            label: "Mix".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        json!(SetGainParams {
            target: "mix".to_owned(),
            gain_db: Decibels::new(10.0).unwrap(),
        }),
    );
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        json!(ProfileNameParams {
            name: "loud".to_owned(),
        }),
    );
    let profile = ConfigStore::new(dir.path()).load_profile("loud").unwrap();
    let bundle = SettingsBundle {
        global: Some(GlobalConfig {
            max_gain_db: 6.0,
            undo_limit: 1,
            ..Default::default()
        }),
        profiles: std::collections::BTreeMap::from([("loud".to_owned(), profile)]),
        ..Default::default()
    };
    let toml = bundle.to_toml_pretty().unwrap();
    let out = call(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_IMPORT,
        json!(SettingsImportParams {
            toml,
            mode: SettingsImportMode::Merge,
            reload_active_profile: true,
        }),
    );
    let RpcOutcome::Result(value) = out.response.outcome else {
        panic!("expected config import success");
    };
    let result: SettingsImportResult = serde_json::from_value(value).unwrap();
    assert!(result.global_updated);
    assert!(
        out.events
            .iter()
            .any(|event| event.topic == EventTopic::Status),
        "config import changing global settings should emit status"
    );
    assert!(
        out.events
            .iter()
            .any(|event| event.topic == EventTopic::Mixer),
        "clamped gains should emit a mixer event"
    );
    let virtual_nodes: Vec<VirtualNodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        Value::Null,
    );
    assert!((virtual_nodes[0].gain_db.get() - 6.0).abs() < 1e-4);
    assert_eq!(engine.active_profile(), Some("loud"));
    let history: Vec<klang_protocol::HistoryEntry> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_LIST,
        Value::Null,
    );
    assert_eq!(history.len(), 1, "imported undo_limit must trim history");
}

#[test]
fn autoeq_import_supports_bw_oct_and_graphic_eq_on_engine() {
    let (_dir, mut engine) = test_engine();
    let _res: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "phones".to_owned(),
            label: "Phones".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );

    let slot: DspSlot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_IMPORT_AUTOEQ,
        json!(ImportAutoEqParams {
            target: "phones".to_owned(),
            contents: "GraphicEQ: 25 2.0; 100 -1.0; 1000 0.5; 8000 -2.5\n".to_owned(),
        }),
    );
    let DspEffectParams::ParametricEq { bands, .. } = slot.effect else {
        panic!("expected ParametricEq");
    };
    assert_eq!(bands.len(), 4);
}

#[test]
fn replace_import_clears_removed_active_profile_and_easyeffects_enforces_gain_ceiling() {
    let (_dir, mut engine) = test_engine();
    let _created: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "phones".to_owned(),
            label: "Phones".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let _saved: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        json!(ProfileNameParams {
            name: "old-profile".to_owned()
        }),
    );

    // Replace import with an empty bundle removes `old-profile` and clears active_profile.
    let _imported: SettingsImportResult = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_IMPORT,
        json!(SettingsImportParams {
            toml: "version = 1\n".to_owned(),
            mode: SettingsImportMode::Replace,
            reload_active_profile: true,
        }),
    );
    let status: klang_protocol::AudioStatus = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_STATUS,
        Value::Null,
    );
    assert_eq!(status.active_profile, None);

    // EasyEffects preset with +18 dB EQ preamp exceeds default +12 dB gain ceiling.
    let hot_ee = r#"{
        "output": {
            "plugins_order": ["equalizer#0"],
            "equalizer#0": {
                "bypass": false,
                "input-gain": 18.0,
                "output-gain": 0.0,
                "left": {
                    "band0": { "type": "Bell", "frequency": 1000.0, "gain": 0.0, "q": 1.0, "mute": false, "solo": false }
                }
            }
        }
    }"#;
    let out = call(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_EASYEFFECTS_IMPORT_PRESET,
        json!(ImportEasyEffectsPresetParams {
            contents: hot_ee.to_owned(),
            direction: None,
            target: Some("phones".to_owned()),
            save_presets_prefix: None,
            replace_chain: false,
        }),
    );
    assert!(matches!(
        out.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));
}

#[test]
fn autosave_persists_active_profile_and_settings_across_restarts_and_profile_create() {
    let (dir, mut engine) = test_engine();
    let initial_cfg: GlobalSettings = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_GET,
        Value::Null,
    );
    assert!(initial_cfg.auto_save);

    let _created: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );

    // Create a new profile copying current topology, then mutate it without manual save.
    let created_profile: ProfileSummary = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_CREATE,
        json!(klang_protocol::CreateProfileParams {
            name: "gaming".to_owned(),
            copy_current: true,
            load: true,
        }),
    );
    assert_eq!(created_profile.name, "gaming");
    assert!(created_profile.active);

    // Duplicate create must be rejected.
    let dup = call(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_CREATE,
        json!(klang_protocol::CreateProfileParams {
            name: "gaming".to_owned(),
            copy_current: false,
            load: false,
        }),
    );
    assert!(matches!(
        dup.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    let _added: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "music".to_owned(),
            label: "Music".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );

    // Shutdown flushes both `profiles/gaming.toml` and `config.toml` (`default_profile = "gaming"`).
    engine.shutdown();

    let store = ConfigStore::new(dir.path());
    let mut restarted =
        crate::KlangEngine::new(Box::new(klang_pw::MockPipeWire::seeded_desktop()), store);
    assert_eq!(restarted.active_profile(), Some("gaming"));
    let vnodes: Vec<VirtualNodeInfo> = call_ok(
        &mut restarted,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        Value::Null,
    );
    assert_eq!(vnodes.len(), 2);

    // Create an empty profile and verify it clears virtual nodes cleanly.
    let empty_prof: ProfileSummary = call_ok(
        &mut restarted,
        ClientSource::Cli,
        method::PROFILE_CREATE,
        json!(klang_protocol::CreateProfileParams {
            name: "clean".to_owned(),
            copy_current: false,
            load: true,
        }),
    );
    assert!(empty_prof.active);
    let after_empty: Vec<VirtualNodeInfo> = call_ok(
        &mut restarted,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        Value::Null,
    );
    assert_eq!(after_empty.len(), 0);

    // Disabling auto_save via config.update persists the setting and stops auto-saving mutations.
    let updated_cfg: GlobalSettings = call_ok(
        &mut restarted,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        json!(UpdateGlobalSettingsParams {
            auto_save: Some(false),
            ..Default::default()
        }),
    );
    assert!(!updated_cfg.auto_save);
}

#[test]
fn system_hello_rejects_incompatible_major_protocol_versions() {
    let (_dir, mut engine) = test_engine();
    let ok = call(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_HELLO,
        json!({
            "protocol": klang_protocol::PROTOCOL_VERSION,
            "client": "test",
            "source": ClientSource::Cli,
        }),
    );
    assert!(matches!(ok.response.outcome, RpcOutcome::Result(_)));

    let incompatible = call(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_HELLO,
        json!({
            "protocol": "2.0",
            "client": "test",
            "source": ClientSource::Cli,
        }),
    );
    assert!(matches!(
        incompatible.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));

    let malformed = call(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_HELLO,
        json!({
            "protocol": "not-a-version",
            "client": "test",
            "source": ClientSource::Cli,
        }),
    );
    assert!(matches!(
        malformed.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));
}
