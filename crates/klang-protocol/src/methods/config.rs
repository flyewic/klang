//! RPC payloads for the `config.*` namespace (settings export/import & EasyEffects migration).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::dsp::DspSlot;

/// Global daemon settings stored in `config.toml` (returned by `config.get` and `config.update`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GlobalSettings {
    /// Name of the profile loaded automatically on `klangd` startup.
    pub default_profile: String,
    /// Maximum allowed gain in dB enforced by `klangd` (`0.0..=18.0`).
    pub max_gain_db: f32,
    /// Maximum undo/redo history depth kept in memory by `klangd`.
    pub undo_limit: usize,
    /// Preferred telemetry frame rate in Hz (`1..=120`).
    pub telemetry_fps: u8,
    /// Whether routing an app automatically remembers a persistent auto-routing rule.
    pub remember_app_routes: bool,
    /// Whether `klangd` automatically persists changes to the active profile and `config.toml`.
    pub auto_save: bool,
}

/// Partial update parameters for `config.update`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateGlobalSettingsParams {
    /// Optional replacement `default_profile` name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    /// Optional replacement `max_gain_db` ceiling (`0.0..=18.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_gain_db: Option<f32>,
    /// Optional replacement `undo_limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_limit: Option<usize>,
    /// Optional replacement `telemetry_fps` (`1..=120`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_fps: Option<u8>,
    /// Optional replacement `remember_app_routes` flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember_app_routes: Option<bool>,
    /// Optional replacement `auto_save` flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_save: Option<bool>,
}

/// Conflict-resolution strategy for `config.import`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingsImportMode {
    /// Merge imported items into the existing config store, preserving unrelated profiles/presets.
    #[default]
    Merge,
    /// Replace existing profiles and presets in the primary store with those in the bundle.
    Replace,
}

/// Result returned by `config.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsExportResult {
    /// Versioned TOML settings bundle containing global config, profiles, presets, and MIDI config.
    pub toml: String,
}

/// Parameters for `config.import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsImportParams {
    /// Raw TOML settings bundle text (as produced by `config.export`).
    pub toml: String,
    /// Whether to merge into or replace existing profiles and presets (defaults to `merge`).
    #[serde(default)]
    pub mode: SettingsImportMode,
    /// When `true` (default), reloads the active profile if it was updated by the import.
    #[serde(default = "default_true")]
    pub reload_active_profile: bool,
}

/// Result returned by `config.import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsImportResult {
    /// Whether `config.toml` was updated.
    pub global_updated: bool,
    /// Whether `midi.toml` was updated.
    pub midi_updated: bool,
    /// Whether `devices.toml` was updated.
    #[serde(default)]
    pub devices_updated: bool,
    /// Profile names written to the config store.
    pub profiles_imported: Vec<String>,
    /// Preset identifiers written to the config store (`"<effect>/<name>"`).
    pub presets_imported: Vec<String>,
    /// Non-fatal warnings encountered during import.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Parameters for `config.import_profile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportProfileParams {
    /// Target profile name (slug, stem of `<name>.toml`).
    pub name: String,
    /// Raw Klang profile TOML text.
    pub toml: String,
    /// When `true`, immediately activates and reconciles the imported profile.
    #[serde(default)]
    pub load: bool,
}

/// EasyEffects signal direction (`output` for playback sinks, `input` for capture sources).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EasyEffectsDirection {
    /// Playback / sink pipeline (`output/*.json`).
    Output,
    /// Capture / source pipeline (`input/*.json`).
    Input,
}

/// Parameters for `config.easyeffects.discover`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiscoverEasyEffectsParams {
    /// Optional explicit EasyEffects config directory path; when omitted, scans default XDG and
    /// Flatpak locations on the daemon host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Discovered EasyEffects preset file metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EasyEffectsPresetInfo {
    /// Preset name (file stem without `.json`).
    pub name: String,
    /// Output (sink) or input (source) direction.
    pub direction: EasyEffectsDirection,
    /// Full filesystem path on the daemon host.
    pub path: String,
}

/// Discovered EasyEffects device autoload mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EasyEffectsAutoloadInfo {
    /// PipeWire `node.name` (e.g. `"alsa_output.usb-headphones"`).
    pub device: String,
    /// Optional human-readable device description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_description: Option<String>,
    /// Optional ALSA/PipeWire device profile name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_profile: Option<String>,
    /// Name of the EasyEffects preset bound to this device.
    pub preset_name: String,
    /// Output (sink) or input (source) direction.
    pub direction: EasyEffectsDirection,
}

/// Result returned by `config.easyeffects.discover`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EasyEffectsDiscoveryResult {
    /// Existing EasyEffects config directories found on disk.
    pub config_dirs: Vec<String>,
    /// Discovered output and input presets.
    pub presets: Vec<EasyEffectsPresetInfo>,
    /// Discovered device autoload rules.
    pub autoloads: Vec<EasyEffectsAutoloadInfo>,
    /// Non-fatal discovery warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Unsupported EasyEffects plugin skipped during conversion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkippedEasyEffectsPluginInfo {
    /// Instance key from `plugins_order` (e.g. `"convolver#0"`).
    pub plugin_key: String,
    /// Normalized plugin type without `#<n>` suffix (e.g. `"convolver"`).
    pub plugin_type: String,
    /// Human-readable reason the plugin was skipped.
    pub reason: String,
}

/// Parameters for `config.easyeffects.import_preset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportEasyEffectsPresetParams {
    /// Raw EasyEffects preset `.json` contents.
    pub contents: String,
    /// Optional direction override (`output` or `input`); auto-detected from JSON root when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<EasyEffectsDirection>,
    /// Optional Klang target node (virtual node ID, hardware `node.name`, or numeric node ID) to
    /// apply the converted DSP chain onto (undoable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Optional preset name prefix; when set, each converted effect is also saved as a reusable
    /// per-effect preset (`<effect>/<prefix>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_presets_prefix: Option<String>,
    /// When `true` and `target` is set, replaces the target's existing DSP chain instead of
    /// appending converted effects.
    #[serde(default)]
    pub replace_chain: bool,
}

/// Result returned by `config.easyeffects.import_preset`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ImportEasyEffectsPresetResult {
    /// Direction parsed from the preset (`output` or `input`).
    pub direction: EasyEffectsDirection,
    /// Converted Klang DSP slots (applied to `target` if one was provided).
    pub slots: Vec<DspSlot>,
    /// Saved preset identifiers (`"<effect>/<name>"`), if `save_presets_prefix` was set.
    #[serde(default)]
    pub saved_presets: Vec<String>,
    /// Unsupported EasyEffects plugins skipped during conversion.
    #[serde(default)]
    pub skipped_plugins: Vec<SkippedEasyEffectsPluginInfo>,
    /// Non-fatal conversion notes.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Parameters for `config.easyeffects.migrate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrateEasyEffectsParams {
    /// Optional explicit EasyEffects config directory path; scans default XDG/Flatpak dirs when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Klang profile name to save migrated `device_fx` mappings into (defaults to `"easyeffects"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    /// When `true` (default), saves converted per-effect presets into `presets/<effect>/`.
    #[serde(default = "default_true")]
    pub save_presets: bool,
    /// When `true`, immediately loads and activates the migrated profile after saving.
    #[serde(default)]
    pub load_profile: bool,
}

/// Result returned by `config.easyeffects.migrate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrateEasyEffectsResult {
    /// Profile name where migrated `device_fx` mappings were saved.
    pub profile_name: String,
    /// Whether the profile was written to disk.
    pub profile_saved: bool,
    /// Whether the profile was activated on the live engine.
    pub profile_loaded: bool,
    /// EasyEffects presets converted (`"output/<name>"` or `"input/<name>"`).
    pub migrated_presets: Vec<String>,
    /// PipeWire `node.name`s mapped into `device_fx` from EasyEffects autoload rules.
    pub mapped_devices: Vec<String>,
    /// Saved Klang per-effect preset identifiers (`"<effect>/<name>"`).
    pub saved_presets: Vec<String>,
    /// Unsupported EasyEffects plugins skipped across all presets.
    pub skipped_plugins: Vec<SkippedEasyEffectsPluginInfo>,
    /// Non-fatal migration warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_wire_types_json_roundtrip() {
        let import_params = SettingsImportParams {
            toml: "version = 1\n".to_owned(),
            mode: SettingsImportMode::Replace,
            reload_active_profile: false,
        };
        let encoded = serde_json::to_string(&import_params).unwrap();
        assert_eq!(
            serde_json::from_str::<SettingsImportParams>(&encoded).unwrap(),
            import_params
        );

        let migrate_params = MigrateEasyEffectsParams {
            path: Some("/tmp/easyeffects".to_owned()),
            profile_name: Some("ee-migrated".to_owned()),
            save_presets: true,
            load_profile: false,
        };
        let m_encoded = serde_json::to_string(&migrate_params).unwrap();
        assert_eq!(
            serde_json::from_str::<MigrateEasyEffectsParams>(&m_encoded).unwrap(),
            migrate_params
        );
    }
}
