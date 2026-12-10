//! TOML configuration, profile, and preset persistence for Klang.
//!
//! All writes use an atomic temp-file + `sync_all` + rename pattern so crashes or power loss
//! never leave half-written TOML files under `$XDG_CONFIG_HOME/klang/`.

mod autoeq;
mod bundle;
mod devices;
mod easyeffects;
mod error;
mod fs;
mod midi;
mod model;
mod plugin;
mod store;
mod theme;

/// Default subdirectory name under `$XDG_CONFIG_HOME`.
pub const CONFIG_DIR_NAME: &str = "klang";

/// System-wide read-only fallback configuration directory.
pub const SYSTEM_CONFIG_DIR: &str = "/etc/klang";

pub use autoeq::{
    AutoEqBand, AutoEqFilterKind, AutoEqProfile, MAX_AUTOEQ_BANDS, format_autoeq, parse_autoeq,
};
pub use bundle::{
    SETTINGS_BUNDLE_VERSION, SettingsBundle, SettingsImportMode, SettingsImportReport,
};
pub use devices::{DeviceBindingConfig, DevicesConfig};
pub use easyeffects::{
    EasyEffectsAutoload, EasyEffectsDirMigration, EasyEffectsDirection, EasyEffectsDiscovery,
    EasyEffectsPresetConversion, EasyEffectsPresetRef, SkippedEasyEffectsPlugin,
    convert_easyeffects_preset, default_easyeffects_dirs, discover_easyeffects,
    migrate_easyeffects_dirs, parse_easyeffects_autoload, sanitize_slug,
};
pub use error::{ConfigError, Result};
pub use fs::validate_slug;
pub use midi::{
    DEFAULT_MIDI_IDLE_DEADBAND, MAX_MIDI_IDLE_DEADBAND, MAX_MIDI_LAYER, MidiActionConfig,
    MidiBindingConfig, MidiButtonModeConfig, MidiConfig, MidiControlConfig, MidiControlKindConfig,
    MidiControlRefConfig, MidiFeedbackConfig, MidiInputModeConfig, MidiMatcherConfig,
    MidiRelativeEncodingConfig, MidiSurfaceConfig, MidiTakeoverConfig, MidiTaperConfig,
};
pub use model::{
    DeviceFxConfig, DspSlotConfig, EffectPresetConfig, GlobalConfig, ProfileConfig,
    RoutingRuleConfig, RuleMatchFieldConfig, VirtualNodeConfig, VirtualNodeKindConfig,
};
pub use plugin::{
    DiscoveredPlugin, PLUGIN_API_VERSION, PluginConfigMeta, PluginManifest, PluginMeta,
    PluginRestartConfig, PluginRuntimeConfig, default_plugin_search_dirs, discover_plugins,
};
pub use store::{ConfigStore, default_config_dir};
pub use theme::{
    DiscoveredThemeFile, GuiStateConfig, THEMES_DIR, ThemeOrigin, discover_theme_files,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn global_config_defaults_and_atomic_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());

        let initial = store.load_global().unwrap();
        assert_eq!(initial, GlobalConfig::default());

        let updated = GlobalConfig {
            default_profile: "streaming".to_owned(),
            max_gain_db: 6.0,
            undo_limit: 50,
            telemetry_fps: 30,
            remember_app_routes: false,
            auto_save: false,
            isolate_plugins: true,
        };
        store.save_global(&updated).unwrap();
        assert_eq!(store.load_global().unwrap(), updated);
    }

    #[test]
    fn profile_and_preset_crud_with_path_traversal_guard() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());

        let mut sends = BTreeMap::new();
        sends.insert("headphones".to_owned(), 0.0);

        let profile = ProfileConfig {
            virtual_nodes: vec![VirtualNodeConfig {
                id: "comms".to_owned(),
                label: "Comms".to_owned(),
                kind: VirtualNodeKindConfig::Sink,
                channels: 2,
                color: Some("#5197ed".to_owned()),
                gain_db: -1.5,
                pan: 0.0,
                muted: false,
                solo: false,
                mono: false,
                sends,
                dsp_chain: vec![DspSlotConfig {
                    slot_id: "trim".to_owned(),
                    effect: "gain".to_owned(),
                    bypassed: false,
                    params: toml::Table::new(),
                }],
            }],
            rules: vec![RoutingRuleConfig {
                id: "rule-1".to_owned(),
                match_field: RuleMatchFieldConfig::Binary,
                pattern: "discord*".to_owned(),
                target: "comms".to_owned(),
            }],
            device_fx: Vec::new(),
        };

        store.save_profile("streaming", &profile).unwrap();
        assert_eq!(store.list_profiles().unwrap(), vec!["streaming"]);
        assert_eq!(store.load_profile("streaming").unwrap(), profile);

        // Path traversal must be rejected.
        assert!(matches!(
            store.load_profile("../etc/passwd"),
            Err(ConfigError::InvalidName { .. })
        ));
        assert!(matches!(
            store.save_profile("a/b", &profile),
            Err(ConfigError::InvalidName { .. })
        ));

        store.delete_profile("streaming").unwrap();
        assert!(matches!(
            store.load_profile("streaming"),
            Err(ConfigError::NotFound { .. })
        ));

        let preset = EffectPresetConfig {
            effect: "gain".to_owned(),
            description: Some("Gentle -3 dB pad".to_owned()),
            params: toml::Table::new(),
        };
        store.save_preset("gain", "pad-3db", &preset).unwrap();
        assert_eq!(store.list_presets("gain").unwrap(), vec!["pad-3db"]);
        assert_eq!(store.load_preset("gain", "pad-3db").unwrap(), preset);
    }
}
