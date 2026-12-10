//! Portable TOML settings bundle export and import for Klang.
//!
//! A [`SettingsBundle`] snapshots global daemon settings (`config.toml`), topology profiles
//! (`profiles/*.toml`), per-effect DSP presets (`presets/<effect>/*.toml`), and MIDI bindings
//! (`midi.toml`) into one human-readable, versioned TOML file.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::devices::DevicesConfig;
use crate::error::{ConfigError, Result};
use crate::fs::validate_slug;
use crate::midi::MidiConfig;
use crate::model::{ChainPresetConfig, EffectPresetConfig, GlobalConfig, ProfileConfig};

/// Current schema version for [`SettingsBundle`].
pub const SETTINGS_BUNDLE_VERSION: u32 = 1;

/// Conflict-resolution strategy when importing a [`SettingsBundle`] into a [`crate::ConfigStore`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsImportMode {
    /// Merge imported items into the existing config store, adding new profiles/presets and
    /// updating ones with matching names while leaving unrelated entries intact.
    #[default]
    Merge,
    /// Replace existing profiles and presets in the store with those contained in the bundle.
    /// Existing profiles/presets not present in the bundle are removed from the primary store.
    Replace,
}

/// Versioned portable bundle of Klang configuration files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsBundle {
    /// Bundle format version (must equal [`SETTINGS_BUNDLE_VERSION`]).
    #[serde(default = "default_bundle_version")]
    pub version: u32,
    /// Optional global daemon configuration (`config.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<GlobalConfig>,
    /// Named topology profiles (`profiles/<name>.toml`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, ProfileConfig>,
    /// Reusable per-effect presets (`presets/<effect>/<name>.toml`), nested as `effect -> name -> preset`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub presets: BTreeMap<String, BTreeMap<String, EffectPresetConfig>>,
    /// Whole-chain DSP presets (`chains/<name>.toml`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chains: BTreeMap<String, ChainPresetConfig>,
    /// Optional MIDI device and binding configuration (`midi.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi: Option<MidiConfig>,
    /// Optional per-device hardware bindings (`devices.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<DevicesConfig>,
}

impl Default for SettingsBundle {
    fn default() -> Self {
        Self {
            version: SETTINGS_BUNDLE_VERSION,
            global: None,
            profiles: BTreeMap::new(),
            presets: BTreeMap::new(),
            chains: BTreeMap::new(),
            midi: None,
            devices: None,
        }
    }
}

impl SettingsBundle {
    /// Parses a [`SettingsBundle`] from TOML text and validates all contained entries.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if the TOML is invalid or fails semantic validation.
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let bundle: Self = toml::from_str(raw).map_err(|err| {
            ConfigError::Validation(format!("invalid settings bundle TOML: {err}"))
        })?;
        bundle.validate()?;
        Ok(bundle)
    }

    /// Serializes this bundle to pretty-printed TOML after validation.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation or TOML serialization fails.
    pub fn to_toml_pretty(&self) -> Result<String> {
        self.validate()?;
        Ok(toml::to_string_pretty(self)?)
    }

    /// Validates bundle version, slugs, and every contained config, profile, preset, and MIDI map.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] or [`ConfigError::InvalidName`] on any invalid entry.
    pub fn validate(&self) -> Result<()> {
        if self.version != SETTINGS_BUNDLE_VERSION {
            return Err(ConfigError::Validation(format!(
                "unsupported settings bundle version {} (expected {})",
                self.version, SETTINGS_BUNDLE_VERSION
            )));
        }
        if let Some(global) = &self.global {
            global.validate()?;
        }
        for (name, profile) in &self.profiles {
            validate_slug("profile", name)?;
            profile.validate()?;
        }
        for (effect, entries) in &self.presets {
            validate_slug("effect", effect)?;
            for (name, preset) in entries {
                validate_slug("preset", name)?;
                if preset.effect != *effect {
                    return Err(ConfigError::Validation(format!(
                        "preset {effect}/{name} declares mismatched effect {:?}",
                        preset.effect
                    )));
                }
            }
        }
        for (name, chain) in &self.chains {
            validate_slug("chain", name)?;
            chain.validate()?;
        }
        if let Some(midi) = &self.midi {
            midi.validate()?;
        }
        if let Some(devices) = &self.devices {
            devices.validate()?;
        }
        Ok(())
    }
}

/// Summary of changes applied by importing a [`SettingsBundle`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsImportReport {
    /// Whether `config.toml` was updated.
    pub global_updated: bool,
    /// Whether `midi.toml` was updated.
    pub midi_updated: bool,
    /// Whether `devices.toml` was updated.
    #[serde(default)]
    pub devices_updated: bool,
    /// Profile names written to the store.
    pub profiles_imported: Vec<String>,
    /// Preset identifiers written to the store (`"<effect>/<name>"`).
    pub presets_imported: Vec<String>,
    /// Non-fatal warnings encountered during import (e.g. read-only system profiles skipped on replace).
    pub warnings: Vec<String>,
}

const fn default_bundle_version() -> u32 {
    SETTINGS_BUNDLE_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{VirtualNodeConfig, VirtualNodeKindConfig};

    #[test]
    fn bundle_toml_roundtrip_and_validation() {
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "studio".to_owned(),
            ProfileConfig {
                virtual_nodes: vec![VirtualNodeConfig {
                    id: "comms".to_owned(),
                    label: "Comms".to_owned(),
                    kind: VirtualNodeKindConfig::Sink,
                    channels: 2,
                    color: None,
                    gain_db: -2.0,
                    pan: 0.0,
                    muted: false,
                    solo: false,
                    mono: false,
                    sends: BTreeMap::new(),
                    dsp_chain: Vec::new(),
                }],
                rules: Vec::new(),
                patchbay_rules: Vec::new(),
                device_fx: Vec::new(),
            },
        );
        let mut eq_presets = BTreeMap::new();
        eq_presets.insert(
            "flat".to_owned(),
            EffectPresetConfig {
                effect: "parametric_eq".to_owned(),
                description: Some("Flat baseline".to_owned()),
                params: toml::Table::new(),
            },
        );
        let mut presets = BTreeMap::new();
        presets.insert("parametric_eq".to_owned(), eq_presets);

        let bundle = SettingsBundle {
            version: SETTINGS_BUNDLE_VERSION,
            global: Some(GlobalConfig::default()),
            profiles,
            presets,
            chains: BTreeMap::new(),
            midi: Some(MidiConfig::default()),
            devices: None,
        };

        let encoded = bundle.to_toml_pretty().unwrap();
        let decoded = SettingsBundle::from_toml_str(&encoded).unwrap();
        assert_eq!(decoded, bundle);
    }

    #[test]
    fn bundle_rejects_bad_version_and_mismatched_preset() {
        let bad_ver = SettingsBundle {
            version: 99,
            ..SettingsBundle::default()
        };
        assert!(matches!(
            bad_ver.validate(),
            Err(ConfigError::Validation(_))
        ));

        let mut presets = BTreeMap::new();
        let mut inner = BTreeMap::new();
        inner.insert(
            "bad".to_owned(),
            EffectPresetConfig {
                effect: "limiter".to_owned(),
                description: None,
                params: toml::Table::new(),
            },
        );
        presets.insert("compressor".to_owned(), inner);
        let bad_preset = SettingsBundle {
            presets,
            ..SettingsBundle::default()
        };
        assert!(matches!(
            bad_preset.validate(),
            Err(ConfigError::Validation(_))
        ));
    }
}
