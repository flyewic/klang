//! Persistent per-device hardware bindings (`$XDG_CONFIG_HOME/klang/devices.toml`).
//!
//! Maps logical aliases (e.g. `headset`, `speakers`, `mic`) to physical PipeWire hardware nodes
//! using stable matchers (`node.name` globs, `device.serial`, `api.bluez5.address`, or
//! `node.description`), with optional ordered `fallback` targets and per-device inline DSP chains
//! that apply across all topology profiles.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};
use crate::fs::validate_slug;
use crate::model::{DspSlotConfig, VirtualNodeKindConfig};

/// Top-level device bindings file stored at `$XDG_CONFIG_HOME/klang/devices.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DevicesConfig {
    /// Named logical device bindings (`[devices.<alias>]`).
    #[serde(default)]
    pub devices: BTreeMap<String, DeviceBindingConfig>,
}

impl DevicesConfig {
    /// Validates all device aliases, matchers, fallback references, and DSP slots.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`] or [`ConfigError::Validation`] if any entry is invalid.
    pub fn validate(&self) -> Result<()> {
        for (alias, binding) in &self.devices {
            validate_slug("device", alias)?;
            binding.validate(alias)?;
        }
        Ok(())
    }
}

/// One hardware device binding (`[devices.<alias>]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceBindingConfig {
    /// Optional direction filter (`sink` or `source`) to disambiguate dual-direction hardware
    /// (such as Bluetooth headsets or USB interfaces) that share a serial or address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<VirtualNodeKindConfig>,
    /// Optional case-insensitive glob matching PipeWire `node.name` (e.g. `"alsa_output.usb-*"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `device.serial`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_serial: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `api.bluez5.address`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth_address: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `node.description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Ordered fallback aliases (or PipeWire `node.name`s) used when this device is disconnected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback: Vec<String>,
    /// Optional inline DSP chain bound to this hardware device across all topology profiles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dsp_chain: Vec<DspSlotConfig>,
}

impl DeviceBindingConfig {
    /// Validates matchers, fallback list, and DSP slot identifiers for `alias`.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if no matcher is specified, a matcher is blank,
    /// `fallback` references `alias` itself, or `dsp_chain` has empty/duplicate `slot_id`s.
    pub fn validate(&self, alias: &str) -> Result<()> {
        let matchers = [
            ("node_name", self.node_name.as_deref()),
            ("device_serial", self.device_serial.as_deref()),
            ("bluetooth_address", self.bluetooth_address.as_deref()),
            ("description", self.description.as_deref()),
        ];
        let mut any_matcher = false;
        for (field, value) in matchers {
            if let Some(raw) = value {
                if raw.trim().is_empty() {
                    return Err(ConfigError::Validation(format!(
                        "device {alias:?} matcher {field} must not be empty"
                    )));
                }
                any_matcher = true;
            }
        }
        if !any_matcher {
            return Err(ConfigError::Validation(format!(
                "device {alias:?} must specify at least one matcher (node_name, device_serial, bluetooth_address, or description)"
            )));
        }

        for fb in &self.fallback {
            if fb.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "device {alias:?} fallback entry must not be empty"
                )));
            }
            if fb == alias {
                return Err(ConfigError::Validation(format!(
                    "device {alias:?} cannot list itself as a fallback"
                )));
            }
        }

        let mut seen_slots = HashSet::new();
        for slot in &self.dsp_chain {
            if slot.slot_id.trim().is_empty() || !seen_slots.insert(slot.slot_id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "device {alias:?} has an empty or duplicate DSP slot_id {:?}",
                    slot.slot_id
                )));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_config_toml_roundtrip_and_validation() {
        let raw = r#"
[devices.headset]
node_name = "bluez_output.*"
bluetooth_address = "AA:BB:CC:DD:EE:FF"
fallback = ["speakers"]

[devices.speakers]
node_name = "alsa_output.pci-*"
"#;
        let parsed: DevicesConfig = toml::from_str(raw).unwrap();
        parsed.validate().unwrap();
        assert_eq!(parsed.devices.len(), 2);
        assert_eq!(parsed.devices["headset"].fallback, vec!["speakers"]);

        let rendered = toml::to_string_pretty(&parsed).unwrap();
        let reparsed: DevicesConfig = toml::from_str(&rendered).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn devices_config_rejects_empty_matchers_and_self_fallback() {
        let mut cfg = DevicesConfig::default();
        cfg.devices
            .insert("bad".to_owned(), DeviceBindingConfig::default());
        assert!(matches!(cfg.validate(), Err(ConfigError::Validation(_))));

        let mut self_fb = DevicesConfig::default();
        self_fb.devices.insert(
            "headset".to_owned(),
            DeviceBindingConfig {
                node_name: Some("bluez_output.*".to_owned()),
                fallback: vec!["headset".to_owned()],
                ..DeviceBindingConfig::default()
            },
        );
        assert!(matches!(
            self_fb.validate(),
            Err(ConfigError::Validation(_))
        ));
    }
}
