//! Human-editable TOML schema for MIDI device and binding configuration (`midi.toml`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};

/// Default idle ADC jitter deadband in 7-bit MIDI ticks.
pub const DEFAULT_MIDI_IDLE_DEADBAND: u8 = 2;

/// Maximum allowed idle ADC jitter deadband in 7-bit MIDI ticks.
pub const MAX_MIDI_IDLE_DEADBAND: u8 = 16;

/// Persistent MIDI device and binding configuration stored at `$XDG_CONFIG_HOME/klang/midi.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MidiConfig {
    /// Display names of ALSA MIDI ports that `klangd` listens to and auto-reconnects on hotplug.
    #[serde(default)]
    pub enabled_ports: Vec<String>,
    /// Idle ADC jitter deadband in 7-bit ticks (`0..=16`).
    #[serde(default = "default_idle_deadband")]
    pub idle_deadband: u8,
    /// Ordered list of MIDI-to-Klang control bindings.
    #[serde(default)]
    pub bindings: Vec<MidiBindingConfig>,
}

impl Default for MidiConfig {
    fn default() -> Self {
        Self {
            enabled_ports: Vec::new(),
            idle_deadband: DEFAULT_MIDI_IDLE_DEADBAND,
            bindings: Vec::new(),
        }
    }
}

/// Persisted MIDI input matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MidiMatcherConfig {
    /// Control Change on `channel` (`0..=15`) and `controller` (`0..=127`).
    Cc {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
        /// CC controller number (`0..=127`).
        controller: u8,
    },
    /// Note On / Note Off on `channel` (`0..=15`) and `note` (`0..=127`).
    Note {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
        /// MIDI note number (`0..=127`).
        note: u8,
    },
    /// Program Change on `channel` (`0..=15`).
    ProgramChange {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
    },
    /// 14-bit Pitch Bend on `channel` (`0..=15`).
    PitchBend {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
    },
}

/// Persisted soft-takeover strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiTakeoverConfig {
    /// Wait for the physical fader to cross the software value.
    #[default]
    Pickup,
    /// Apply every physical fader movement immediately.
    Immediate,
}

/// Persisted gain taper curve.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiTaperConfig {
    /// Smooth perceptual audio fader taper.
    #[default]
    AudioDb,
    /// Linear interpolation between `min_db` and `max_db`.
    Linear,
}

/// Persisted button behavior.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiButtonModeConfig {
    /// Toggle on rising edge.
    #[default]
    Toggle,
    /// Active while pressed, inactive on release.
    Momentary,
    /// One-shot trigger on rising edge.
    Trigger,
}

/// Persisted action triggered by a MIDI binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MidiActionConfig {
    /// Continuous fader gain in decibels.
    Gain {
        /// Target virtual ID, PipeWire node name, or numeric node ID.
        target: String,
        /// Floor gain in dB.
        #[serde(default = "default_min_db")]
        min_db: f32,
        /// Ceiling gain in dB.
        #[serde(default = "default_max_db")]
        max_db: f32,
        /// Gain taper curve.
        #[serde(default)]
        taper: MidiTaperConfig,
        /// Takeover mode.
        #[serde(default)]
        takeover: MidiTakeoverConfig,
    },
    /// Continuous stereo balance pan (`-1.0..=1.0`).
    Pan {
        /// Target virtual strip ID.
        target: String,
        /// Takeover mode.
        #[serde(default)]
        takeover: MidiTakeoverConfig,
    },
    /// Mute control.
    Mute {
        /// Target virtual ID, PipeWire node name, or numeric node ID.
        target: String,
        /// Button mode.
        #[serde(default)]
        mode: MidiButtonModeConfig,
    },
    /// Solo control.
    Solo {
        /// Target virtual strip ID.
        target: String,
        /// Button mode.
        #[serde(default)]
        mode: MidiButtonModeConfig,
    },
    /// Mono sum control.
    Mono {
        /// Target virtual strip ID.
        target: String,
        /// Button mode.
        #[serde(default)]
        mode: MidiButtonModeConfig,
    },
    /// DSP chain or slot bypass control.
    DspBypass {
        /// Target virtual ID or hardware device `node.name`.
        target: String,
        /// Optional slot ID (`None` targets the whole chain).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot_id: Option<String>,
        /// Button mode.
        #[serde(default)]
        mode: MidiButtonModeConfig,
    },
    /// Continuous DSP effect parameter (e.g. `"band.0.gain_db"` on a parametric EQ).
    DspParam {
        /// Target virtual ID or hardware device `node.name`.
        target: String,
        /// Target DSP slot ID (e.g. `"slot-1"`).
        slot_id: String,
        /// Parameter identifier (e.g. `"band.0.gain_db"`, `"preamp_db"`, `"threshold_db"`).
        param: String,
        /// Value at MIDI 0.
        #[serde(default = "default_dsp_param_min")]
        min: f32,
        /// Value at MIDI 127.
        #[serde(default = "default_dsp_param_max")]
        max: f32,
        /// Takeover mode.
        #[serde(default)]
        takeover: MidiTakeoverConfig,
    },
    /// Load a named Klang profile.
    LoadProfile {
        /// Profile name.
        name: String,
    },
    /// Undo the most recent transaction.
    Undo,
    /// Redo the most recently undone transaction.
    Redo,
}

/// One persisted MIDI binding in `midi.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MidiBindingConfig {
    /// Stable unique binding identifier.
    pub id: String,
    /// Optional user-facing label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether this binding is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional MIDI port display name filter (`None` = any enabled device).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// MIDI message selector.
    pub matcher: MidiMatcherConfig,
    /// Target action.
    pub action: MidiActionConfig,
}

impl MidiConfig {
    /// Validates MIDI ranges, deadband bounds, and unique binding IDs.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any field is out of range or duplicated.
    pub fn validate(&self) -> Result<()> {
        if self.idle_deadband > MAX_MIDI_IDLE_DEADBAND {
            return Err(ConfigError::Validation(format!(
                "midi.idle_deadband must be in 0..={MAX_MIDI_IDLE_DEADBAND}, got {}",
                self.idle_deadband
            )));
        }
        let mut seen_ids = HashSet::new();
        for (idx, binding) in self.bindings.iter().enumerate() {
            if binding.id.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: id must not be empty"
                )));
            }
            if !seen_ids.insert(binding.id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: duplicate binding id {:?}",
                    binding.id
                )));
            }
            validate_matcher(idx, binding.matcher)?;
            validate_action(idx, &binding.action)?;
        }
        Ok(())
    }
}

fn validate_matcher(idx: usize, matcher: MidiMatcherConfig) -> Result<()> {
    match matcher {
        MidiMatcherConfig::Cc {
            channel,
            controller,
        } => {
            if channel > 15 {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: channel {channel} out of range (expected 0..=15)"
                )));
            }
            if controller > 127 {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: controller {controller} out of range (expected 0..=127)"
                )));
            }
        }
        MidiMatcherConfig::Note { channel, note } => {
            if channel > 15 {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: channel {channel} out of range (expected 0..=15)"
                )));
            }
            if note > 127 {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: note {note} out of range (expected 0..=127)"
                )));
            }
        }
        MidiMatcherConfig::ProgramChange { channel } | MidiMatcherConfig::PitchBend { channel } => {
            if channel > 15 {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: channel {channel} out of range (expected 0..=15)"
                )));
            }
        }
    }
    Ok(())
}

fn validate_action(idx: usize, action: &MidiActionConfig) -> Result<()> {
    match action {
        MidiActionConfig::Gain {
            target,
            min_db,
            max_db,
            ..
        } => {
            if target.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: gain target must not be empty"
                )));
            }
            if !min_db.is_finite() || !max_db.is_finite() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: gain min_db/max_db must be finite"
                )));
            }
            if !(-120.0..=18.0).contains(min_db) || !(-120.0..=18.0).contains(max_db) {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: gain range [{min_db}, {max_db}] must be within [-120.0, 18.0]"
                )));
            }
        }
        MidiActionConfig::Pan { target, .. }
        | MidiActionConfig::Mute { target, .. }
        | MidiActionConfig::Solo { target, .. }
        | MidiActionConfig::Mono { target, .. }
        | MidiActionConfig::DspBypass { target, .. } => {
            if target.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: action target must not be empty"
                )));
            }
        }
        MidiActionConfig::DspParam {
            target,
            slot_id,
            param,
            min,
            max,
            ..
        } => {
            if target.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: dsp_param target must not be empty"
                )));
            }
            if slot_id.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: dsp_param slot_id must not be empty"
                )));
            }
            if param.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: dsp_param param must not be empty"
                )));
            }
            if !min.is_finite() || !max.is_finite() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: dsp_param min/max must be finite"
                )));
            }
        }
        MidiActionConfig::LoadProfile { name } => {
            if name.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: profile name must not be empty"
                )));
            }
        }
        MidiActionConfig::Undo | MidiActionConfig::Redo => {}
    }
    Ok(())
}

const fn default_idle_deadband() -> u8 {
    DEFAULT_MIDI_IDLE_DEADBAND
}

const fn default_min_db() -> f32 {
    -60.0
}

const fn default_max_db() -> f32 {
    6.0
}

const fn default_dsp_param_min() -> f32 {
    -12.0
}

const fn default_dsp_param_max() -> f32 {
    12.0
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_config_toml_roundtrip_and_validation() {
        let cfg = MidiConfig {
            enabled_ports: vec!["SZ-MINICONTROL MIDI 1".to_owned()],
            idle_deadband: 3,
            bindings: vec![MidiBindingConfig {
                id: "midi-1".to_owned(),
                label: Some("Mic Fader".to_owned()),
                enabled: true,
                device: Some("SZ-MINICONTROL MIDI 1".to_owned()),
                matcher: MidiMatcherConfig::Cc {
                    channel: 0,
                    controller: 3,
                },
                action: MidiActionConfig::Gain {
                    target: "mic".to_owned(),
                    min_db: -60.0,
                    max_db: 6.0,
                    taper: MidiTaperConfig::AudioDb,
                    takeover: MidiTakeoverConfig::Pickup,
                },
            }],
        };

        cfg.validate().unwrap();
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let decoded: MidiConfig = toml::from_str(&raw).unwrap();
        assert_eq!(decoded, cfg);
    }

    #[test]
    fn midi_config_rejects_invalid_channel_controller_and_deadband() {
        let bad_deadband = MidiConfig {
            idle_deadband: 20,
            ..MidiConfig::default()
        };
        assert!(matches!(
            bad_deadband.validate(),
            Err(ConfigError::Validation(_))
        ));

        let bad_channel = MidiConfig {
            bindings: vec![MidiBindingConfig {
                id: "b1".to_owned(),
                label: None,
                enabled: true,
                device: None,
                matcher: MidiMatcherConfig::Cc {
                    channel: 16,
                    controller: 7,
                },
                action: MidiActionConfig::Undo,
            }],
            ..MidiConfig::default()
        };
        assert!(matches!(
            bad_channel.validate(),
            Err(ConfigError::Validation(_))
        ));

        let bad_cc = MidiConfig {
            bindings: vec![MidiBindingConfig {
                id: "b1".to_owned(),
                label: None,
                enabled: true,
                device: None,
                matcher: MidiMatcherConfig::Cc {
                    channel: 0,
                    controller: 128,
                },
                action: MidiActionConfig::Undo,
            }],
            ..MidiConfig::default()
        };
        assert!(matches!(bad_cc.validate(), Err(ConfigError::Validation(_))));
    }
}
