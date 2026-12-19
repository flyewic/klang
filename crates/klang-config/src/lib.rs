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
mod resume;
mod store;
#[cfg(test)]
mod tests;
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
pub use fs::{read_bounded_string, validate_slug};
pub use midi::{
    DEFAULT_MIDI_IDLE_DEADBAND, MAX_MIDI_IDLE_DEADBAND, MAX_MIDI_LAYER, MidiActionConfig,
    MidiBindingConfig, MidiButtonModeConfig, MidiConfig, MidiControlConfig, MidiControlKindConfig,
    MidiControlRefConfig, MidiFeedbackConfig, MidiInputModeConfig, MidiMatcherConfig,
    MidiRelativeEncodingConfig, MidiSurfaceConfig, MidiTakeoverConfig, MidiTaperConfig,
};
pub use model::{
    ChainPresetConfig, DeviceFxConfig, DspSlotConfig, EffectPresetConfig, GlobalConfig,
    PatchbayRuleActionConfig, PatchbayRuleConfig, ProfileConfig, RoutingRuleConfig,
    RuleMatchFieldConfig, VirtualNodeConfig, VirtualNodeKindConfig, is_lowercase_slug,
};
pub use plugin::{
    DiscoveredPlugin, PLUGIN_API_VERSION, PluginConfigMeta, PluginManifest, PluginMeta,
    PluginRestartConfig, PluginRuntimeConfig, default_plugin_search_dirs, discover_plugins,
};
pub use resume::{
    RESUME_FILE_NAME, RESUME_MAX_AGE, RESUME_STATE_VERSION, ResumeState, save_resume_state,
    take_resume_state,
};
pub use store::{ConfigStore, default_config_dir, resolve_config_dir};
pub use theme::{
    DiscoveredThemeFile, GuiStateConfig, NodeGroupConfig, THEMES_DIR, ThemeOrigin, WindowGeometry,
    discover_theme_files,
};
