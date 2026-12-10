//! Human-editable TOML schemas for global config, topology profiles, and DSP presets.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};

/// Global daemon configuration stored at `$XDG_CONFIG_HOME/klang/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalConfig {
    /// Name of the profile loaded automatically on `klangd` startup.
    #[serde(default = "default_profile_name")]
    pub default_profile: String,
    /// Maximum allowed gain in dB enforced by `klangd` (clamped to `<= 18.0`).
    #[serde(default = "default_max_gain_db")]
    pub max_gain_db: f32,
    /// Maximum undo/redo history depth kept in memory by `klangd`.
    #[serde(default = "default_undo_limit")]
    pub undo_limit: usize,
    /// Preferred telemetry frame rate in Hz for clients that do not specify one.
    #[serde(default = "default_telemetry_fps")]
    pub telemetry_fps: u8,
    /// Whether dragging/routing an app automatically creates a persistent auto-routing rule.
    #[serde(default = "default_true")]
    pub remember_app_routes: bool,
    /// Whether `klangd` automatically saves changes to the active profile and `config.toml`.
    #[serde(default = "default_true")]
    pub auto_save: bool,
    /// Whether `klangd` hosts third-party native CLAP/LV2 plugins in isolated worker subprocesses
    /// so a crashing or hanging plugin is bypassed without taking down `klangd`.
    #[serde(default)]
    pub isolate_plugins: bool,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            default_profile: default_profile_name(),
            max_gain_db: default_max_gain_db(),
            undo_limit: default_undo_limit(),
            telemetry_fps: default_telemetry_fps(),
            remember_app_routes: true,
            auto_save: true,
            isolate_plugins: false,
        }
    }
}

impl GlobalConfig {
    /// Validates semantic constraints on global settings.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any setting is out of bounds.
    pub fn validate(&self) -> Result<()> {
        if !self.max_gain_db.is_finite() || !(0.0..=18.0).contains(&self.max_gain_db) {
            return Err(ConfigError::Validation(format!(
                "max_gain_db must be finite and in [0.0, 18.0], got {}",
                self.max_gain_db
            )));
        }
        if self.telemetry_fps == 0 || self.telemetry_fps > 120 {
            return Err(ConfigError::Validation(format!(
                "telemetry_fps must be in 1..=120, got {}",
                self.telemetry_fps
            )));
        }
        Ok(())
    }
}

/// Kind of Klang-managed virtual node persisted in a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualNodeKindConfig {
    /// Virtual sink accepting application playback streams.
    Sink,
    /// Virtual source exposing processed audio to capture apps.
    Source,
}

/// Stream metadata field matched by a persisted auto-routing rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatchFieldConfig {
    /// Matches `application.process.binary`.
    Binary,
    /// Matches `application.name`.
    AppName,
    /// Matches `media.role`.
    MediaRole,
}

/// Persistent auto-routing rule stored inside a [`ProfileConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRuleConfig {
    /// Unique rule identifier.
    pub id: String,
    /// Stream metadata field to match against.
    pub match_field: RuleMatchFieldConfig,
    /// Case-insensitive glob pattern.
    pub pattern: String,
    /// Target virtual or hardware node ID.
    pub target: String,
}

/// Persisted DSP effect slot inside a virtual node's chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DspSlotConfig {
    /// Stable slot identifier within the chain.
    pub slot_id: String,
    /// Effect type ID matching `klang_effects` registry (e.g. `"parametric_eq"`, `"gain"`).
    pub effect: String,
    /// Whether this slot is bypassed.
    #[serde(default)]
    pub bypassed: bool,
    /// Effect-specific TOML parameter table.
    #[serde(default)]
    pub params: toml::Table,
}

/// Persisted Klang-managed virtual sink or source inside a [`ProfileConfig`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualNodeConfig {
    /// Stable logical identifier (e.g. `"comms"`, `"stream-mic"`).
    pub id: String,
    /// Human-readable display label.
    pub label: String,
    /// Virtual sink or virtual source.
    pub kind: VirtualNodeKindConfig,
    /// Audio channel count (`1` or `2`).
    #[serde(default = "default_stereo")]
    pub channels: u16,
    /// Optional accent color token/hex for UI clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Mixer gain in dB.
    #[serde(default)]
    pub gain_db: f32,
    /// Stereo balance pan in `[-1.0, 1.0]`.
    #[serde(default)]
    pub pan: f32,
    /// Mute flag.
    #[serde(default)]
    pub muted: bool,
    /// Solo flag.
    #[serde(default)]
    pub solo: bool,
    /// Mono sum flag.
    #[serde(default)]
    pub mono: bool,
    /// Per-destination send gains (`target_id -> gain_db`).
    #[serde(default)]
    pub sends: BTreeMap<String, f32>,
    /// Ordered inline DSP chain attached to this node.
    #[serde(default)]
    pub dsp_chain: Vec<DspSlotConfig>,
}

/// Persisted inline DSP chain on a hardware sink or source (device FX).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceFxConfig {
    /// Stable PipeWire `node.name` of the device (e.g. `"alsa_output.usb-headphones"`).
    pub node_name: String,
    /// Ordered inline DSP chain applied to everything played to (sinks) or captured from
    /// (sources) the device.
    #[serde(default)]
    pub dsp_chain: Vec<DspSlotConfig>,
}

/// Action performed by a persistent port-to-port patchbay connection rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchbayRuleActionConfig {
    /// Ensure matching output and input ports/nodes remain linked.
    #[default]
    Connect,
    /// Ensure matching links are disconnected whenever discovered.
    Block,
}

/// Persistent port-to-port patchbay connection rule stored inside a [`ProfileConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchbayRuleConfig {
    /// Unique rule identifier.
    pub id: String,
    /// Case-insensitive glob matching PipeWire `node.name` or Klang virtual node ID.
    pub output_node: String,
    /// Optional case-insensitive glob matching output port name or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_port: Option<String>,
    /// Case-insensitive glob matching PipeWire `node.name` or Klang virtual node ID.
    pub input_node: String,
    /// Optional case-insensitive glob matching input port name or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_port: Option<String>,
    /// Whether to maintain or block matching links.
    #[serde(default)]
    pub action: PatchbayRuleActionConfig,
    /// Whether this rule is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Full topology profile persisted at `$XDG_CONFIG_HOME/klang/profiles/<name>.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileConfig {
    /// Ordered Klang-managed virtual sinks and sources.
    #[serde(default)]
    pub virtual_nodes: Vec<VirtualNodeConfig>,
    /// Persistent application auto-routing rules.
    #[serde(default)]
    pub rules: Vec<RoutingRuleConfig>,
    /// Persistent port-to-port patchbay connection rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patchbay_rules: Vec<PatchbayRuleConfig>,
    /// Inline DSP chains on hardware devices, keyed by `node.name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_fx: Vec<DeviceFxConfig>,
}

impl ProfileConfig {
    /// Validates virtual node IDs, channel counts, gains, pans, sends, DSP slot IDs, and
    /// routing rule IDs in this profile.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any virtual node, DSP slot, or rule has invalid
    /// settings.
    #[expect(
        clippy::too_many_lines,
        reason = "sequential validation across virtual nodes, device FX, routing rules, and patchbay rules"
    )]
    pub fn validate(&self) -> Result<()> {
        let mut seen_ids = std::collections::HashSet::new();
        for node in &self.virtual_nodes {
            if !is_lowercase_slug(&node.id) {
                return Err(ConfigError::Validation(format!(
                    "virtual node id {:?} must be a non-empty lowercase slug ([a-z0-9_-]+)",
                    node.id
                )));
            }
            if !seen_ids.insert(node.id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate virtual node id {:?}",
                    node.id
                )));
            }
            if node.channels == 0 || node.channels > 8 {
                return Err(ConfigError::Validation(format!(
                    "virtual node {:?} has unsupported channel count {} (expected 1..=8)",
                    node.id, node.channels
                )));
            }
            if !node.gain_db.is_finite() {
                return Err(ConfigError::Validation(format!(
                    "virtual node {:?} gain_db must be finite",
                    node.id
                )));
            }
            if !node.pan.is_finite() || !(-1.0..=1.0).contains(&node.pan) {
                return Err(ConfigError::Validation(format!(
                    "virtual node {:?} pan must be in [-1.0, 1.0]",
                    node.id
                )));
            }
            for (target, gain_db) in &node.sends {
                if !gain_db.is_finite() {
                    return Err(ConfigError::Validation(format!(
                        "virtual node {:?} send gain for {:?} must be finite",
                        node.id, target
                    )));
                }
            }
            let mut seen_slots = std::collections::HashSet::new();
            for slot in &node.dsp_chain {
                if slot.slot_id.trim().is_empty() {
                    return Err(ConfigError::Validation(format!(
                        "virtual node {:?} DSP slot_id must not be empty",
                        node.id
                    )));
                }
                if !seen_slots.insert(slot.slot_id.as_str()) {
                    return Err(ConfigError::Validation(format!(
                        "virtual node {:?} has duplicate DSP slot_id {:?}",
                        node.id, slot.slot_id
                    )));
                }
            }
        }
        let mut seen_devices = std::collections::HashSet::new();
        for device in &self.device_fx {
            if device.node_name.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "device_fx node_name must not be empty".to_owned(),
                ));
            }
            if !seen_devices.insert(device.node_name.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate device_fx entry for {:?}",
                    device.node_name
                )));
            }
            let mut seen_slots = std::collections::HashSet::new();
            for slot in &device.dsp_chain {
                if slot.slot_id.trim().is_empty() || !seen_slots.insert(slot.slot_id.as_str()) {
                    return Err(ConfigError::Validation(format!(
                        "device_fx {:?} has an empty or duplicate DSP slot_id {:?}",
                        device.node_name, slot.slot_id
                    )));
                }
            }
        }
        let mut seen_rule_ids = std::collections::HashSet::new();
        for rule in &self.rules {
            if rule.id.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "routing rule id must not be empty".to_owned(),
                ));
            }
            if !seen_rule_ids.insert(rule.id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate routing rule id {:?}",
                    rule.id
                )));
            }
        }
        let mut seen_patchbay_ids = std::collections::HashSet::new();
        for rule in &self.patchbay_rules {
            if rule.id.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "patchbay rule id must not be empty".to_owned(),
                ));
            }
            if !seen_patchbay_ids.insert(rule.id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate patchbay rule id {:?}",
                    rule.id
                )));
            }
            if rule.output_node.trim().is_empty() || rule.input_node.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "patchbay rule {:?} must specify non-empty output_node and input_node",
                    rule.id
                )));
            }
        }
        Ok(())
    }
}

/// Returns `true` if `value` is a non-empty lowercase slug (`[a-z0-9_-]+`).
pub fn is_lowercase_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Reusable per-effect preset persisted at `$XDG_CONFIG_HOME/klang/presets/<effect>/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectPresetConfig {
    /// Effect type ID (e.g. `"parametric_eq"`, `"compressor"`).
    pub effect: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Effect-specific TOML parameter table.
    #[serde(default)]
    pub params: toml::Table,
}

/// Reusable whole-chain DSP preset persisted at `$XDG_CONFIG_HOME/klang/chains/<name>.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChainPresetConfig {
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Ordered DSP effect slots in this chain preset.
    #[serde(default)]
    pub slots: Vec<DspSlotConfig>,
}

impl ChainPresetConfig {
    /// Validates that every slot has a non-empty, unique `slot_id`.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any slot ID is empty or duplicated.
    pub fn validate(&self) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        for slot in &self.slots {
            if slot.slot_id.trim().is_empty() || !seen.insert(slot.slot_id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "chain preset has an empty or duplicate DSP slot_id {:?}",
                    slot.slot_id
                )));
            }
        }
        Ok(())
    }
}

fn default_profile_name() -> String {
    "default".to_owned()
}

const fn default_max_gain_db() -> f32 {
    12.0
}

const fn default_undo_limit() -> usize {
    100
}

const fn default_telemetry_fps() -> u8 {
    60
}

const fn default_true() -> bool {
    true
}

const fn default_stereo() -> u16 {
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node(id: &str) -> VirtualNodeConfig {
        VirtualNodeConfig {
            id: id.to_owned(),
            label: "Sample".to_owned(),
            kind: VirtualNodeKindConfig::Sink,
            channels: 2,
            color: None,
            gain_db: 0.0,
            pan: 0.0,
            muted: false,
            solo: false,
            mono: false,
            sends: BTreeMap::new(),
            dsp_chain: Vec::new(),
        }
    }

    fn sample_slot(slot_id: &str) -> DspSlotConfig {
        DspSlotConfig {
            slot_id: slot_id.to_owned(),
            effect: "gain".to_owned(),
            bypassed: false,
            params: toml::Table::new(),
        }
    }

    fn sample_rule(id: &str) -> RoutingRuleConfig {
        RoutingRuleConfig {
            id: id.to_owned(),
            match_field: RuleMatchFieldConfig::Binary,
            pattern: "firefox*".to_owned(),
            target: "comms".to_owned(),
        }
    }

    #[test]
    fn profile_validation_enforces_lowercase_slug_node_ids() {
        for valid in ["comms", "stream-mic", "aux_1"] {
            let profile = ProfileConfig {
                virtual_nodes: vec![sample_node(valid)],
                rules: Vec::new(),
                patchbay_rules: Vec::new(),
                device_fx: Vec::new(),
            };
            assert!(profile.validate().is_ok(), "expected {valid:?} to be valid");
        }

        for invalid in ["", "Comms", "my sink", "a.b", "a/b", "  comms  "] {
            let profile = ProfileConfig {
                virtual_nodes: vec![sample_node(invalid)],
                rules: Vec::new(),
                patchbay_rules: Vec::new(),
                device_fx: Vec::new(),
            };
            assert!(
                matches!(profile.validate(), Err(ConfigError::Validation(_))),
                "expected {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn profile_validation_rejects_duplicate_dsp_slot_ids_within_node() {
        let mut node = sample_node("comms");
        node.dsp_chain = vec![sample_slot("trim"), sample_slot("trim")];
        let dup_profile = ProfileConfig {
            virtual_nodes: vec![node],
            rules: Vec::new(),
            patchbay_rules: Vec::new(),
            device_fx: Vec::new(),
        };
        assert!(matches!(
            dup_profile.validate(),
            Err(ConfigError::Validation(_))
        ));

        // Same slot_id on two distinct nodes is allowed.
        let mut node_a = sample_node("comms");
        node_a.dsp_chain = vec![sample_slot("trim")];
        let mut node_b = sample_node("music");
        node_b.dsp_chain = vec![sample_slot("trim")];
        let ok_profile = ProfileConfig {
            virtual_nodes: vec![node_a, node_b],
            rules: Vec::new(),
            patchbay_rules: Vec::new(),
            device_fx: Vec::new(),
        };
        assert!(ok_profile.validate().is_ok());
    }

    #[test]
    fn profile_validation_rejects_duplicate_and_empty_rule_ids() {
        let dup = ProfileConfig {
            virtual_nodes: Vec::new(),
            rules: vec![sample_rule("rule-1"), sample_rule("rule-1")],
            patchbay_rules: Vec::new(),
            device_fx: Vec::new(),
        };
        assert!(matches!(dup.validate(), Err(ConfigError::Validation(_))));

        let empty = ProfileConfig {
            virtual_nodes: Vec::new(),
            rules: vec![sample_rule("   ")],
            patchbay_rules: Vec::new(),
            device_fx: Vec::new(),
        };
        assert!(matches!(empty.validate(), Err(ConfigError::Validation(_))));
    }

    #[test]
    fn profile_validation_rejects_non_finite_send_gains() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut node = sample_node("comms");
            node.sends.insert("headphones".to_owned(), bad);
            let profile = ProfileConfig {
                virtual_nodes: vec![node],
                rules: Vec::new(),
                patchbay_rules: Vec::new(),
                device_fx: Vec::new(),
            };
            assert!(
                matches!(profile.validate(), Err(ConfigError::Validation(_))),
                "expected send gain {bad:?} to be rejected"
            );
        }

        // Verify TOML `nan` and `inf` literals are caught after deserialization.
        let raw = r#"
[[virtual_nodes]]
id = "comms"
label = "Comms"
kind = "sink"

[virtual_nodes.sends]
headphones = nan
"#;
        let parsed: ProfileConfig = toml::from_str(raw).unwrap();
        assert!(matches!(parsed.validate(), Err(ConfigError::Validation(_))));
    }
}
