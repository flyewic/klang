//! Headless integration tests for `config.*` settings import/export, AutoEQ, and EasyEffects migration.

use std::fs;

use klang_protocol::{
    ClientSource, CreateVirtualParams, DspEffectParams, DspSlot, EasyEffectsDirection,
    EasyEffectsDiscoveryResult, ImportAutoEqParams, ImportEasyEffectsPresetParams,
    ImportEasyEffectsPresetResult, ImportProfileParams, MigrateEasyEffectsParams,
    MigrateEasyEffectsResult, ProfileNameParams, ProfileSummary, SettingsExportResult,
    SettingsImportMode, SettingsImportParams, SettingsImportResult, TargetNodeParams,
    UndoRedoParams, VirtualNodeKind, methods::method,
};
use serde_json::{Value, json};

use super::{call_ok, test_engine};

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
    let out = super::call(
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
        klang_protocol::RpcOutcome::Error(err) if err.code == klang_protocol::RpcErrorCode::SAFETY_LIMIT
    ));
}

#[test]
fn autosave_persists_active_profile_and_settings_across_restarts_and_profile_create() {
    let (dir, mut engine) = test_engine();
    let initial_cfg: klang_protocol::GlobalSettings = call_ok(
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
    let dup = super::call(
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
        klang_protocol::RpcOutcome::Error(err) if err.code == klang_protocol::RpcErrorCode::INVALID_PARAMS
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

    let store = klang_config::ConfigStore::new(dir.path());
    let mut restarted =
        crate::KlangEngine::new(Box::new(klang_pw::MockPipeWire::seeded_desktop()), store);
    assert_eq!(restarted.active_profile(), Some("gaming"));
    let vnodes: Vec<klang_protocol::VirtualNodeInfo> = call_ok(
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
    let after_empty: Vec<klang_protocol::VirtualNodeInfo> = call_ok(
        &mut restarted,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        Value::Null,
    );
    assert_eq!(after_empty.len(), 0);

    // Disabling auto_save via config.update persists the setting and stops auto-saving mutations.
    let updated_cfg: klang_protocol::GlobalSettings = call_ok(
        &mut restarted,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        json!(klang_protocol::UpdateGlobalSettingsParams {
            auto_save: Some(false),
            ..Default::default()
        }),
    );
    assert!(!updated_cfg.auto_save);
}
