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
    /// Controller surfaces (layouts of named physical controls).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<MidiSurfaceConfig>,
}

impl Default for MidiConfig {
    fn default() -> Self {
        Self {
            enabled_ports: Vec::new(),
            idle_deadband: DEFAULT_MIDI_IDLE_DEADBAND,
            bindings: Vec::new(),
            surfaces: Vec::new(),
        }
    }
}

/// Highest shift layer a binding may use.
pub const MAX_MIDI_LAYER: u8 = 1;

/// Persisted relative encoder increment encoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiRelativeEncodingConfig {
    /// `1..=63` up, `127..=65` down.
    #[default]
    TwosComplement,
    /// Centered on 64.
    BinaryOffset,
    /// Bit 6 is the sign.
    SignedBit,
}

/// Persisted control input mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MidiInputModeConfig {
    /// Absolute position or press/release.
    #[default]
    Absolute,
    /// Hardware-latching button.
    Latching,
    /// Endless encoder increments.
    Relative {
        /// Increment encoding.
        encoding: MidiRelativeEncodingConfig,
    },
}

impl MidiInputModeConfig {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde skip_serializing_if passes a reference"
    )]
    const fn is_absolute(&self) -> bool {
        matches!(self, Self::Absolute)
    }
}

/// Persisted physical control shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiControlKindConfig {
    /// Linear fader.
    #[default]
    Fader,
    /// Rotary pot.
    Knob,
    /// Endless encoder.
    Encoder,
    /// Push button.
    Button,
    /// Velocity pad.
    Pad,
}

/// Persisted reference to a surface control.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MidiControlRefConfig {
    /// Surface ID.
    pub surface: String,
    /// Control ID.
    pub control: String,
}

/// Persisted LED/ring/motor feedback output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MidiFeedbackConfig {
    /// Message to send (`None` echoes the input matcher).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<MidiMatcherConfig>,
    /// Value sent for "on".
    #[serde(default = "default_on_value")]
    pub on_value: u8,
    /// Value sent for "off".
    #[serde(default)]
    pub off_value: u8,
}

/// One persisted physical control on a surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiControlConfig {
    /// Control ID (unique within the surface).
    pub id: String,
    /// Optional label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Physical shape.
    pub kind: MidiControlKindConfig,
    /// Grid column.
    pub col: u8,
    /// Grid row.
    pub row: u8,
    /// Number of vertical grid rows this control spans (default `1`).
    #[serde(default = "default_row_span", skip_serializing_if = "is_one")]
    pub row_span: u8,
    /// Number of horizontal grid columns this control spans (default `1`).
    #[serde(default = "default_row_span", skip_serializing_if = "is_one")]
    pub col_span: u8,
    /// Learned matcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<MidiMatcherConfig>,
    /// Whether `matcher` was confirmed on the hardware.
    #[serde(default)]
    pub confirmed: bool,
    /// Input mode.
    #[serde(default, skip_serializing_if = "MidiInputModeConfig::is_absolute")]
    pub input: MidiInputModeConfig,
    /// Feedback output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<MidiFeedbackConfig>,
}

/// One persisted controller surface. Also the format of standalone, shareable surface files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiSurfaceConfig {
    /// Surface ID (lowercase slug).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional human-readable description shown when this file is used as a template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Case-insensitive port-name glob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_match: Option<String>,
    /// Concrete port this surface listens to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Shift button control ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<String>,
    /// Physical controls.
    #[serde(default, rename = "control")]
    pub controls: Vec<MidiControlConfig>,
}

impl MidiSurfaceConfig {
    /// Validates IDs, matcher ranges, and the shift reference.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] describing the first problem found.
    pub fn validate(&self) -> Result<()> {
        let at = format!("surface {:?}", self.id);
        if !is_slug(&self.id) {
            return Err(ConfigError::Validation(format!(
                "{at}: id must be a non-empty lowercase slug (a-z, 0-9, '-')"
            )));
        }
        if self.name.trim().is_empty() {
            return Err(ConfigError::Validation(format!(
                "{at}: name must not be empty"
            )));
        }
        let mut seen = HashSet::new();
        for control in &self.controls {
            if control.id.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "{at}: control id must not be empty"
                )));
            }
            if !seen.insert(control.id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "{at}: duplicate control id {:?}",
                    control.id
                )));
            }
            if let Some(m) = control.matcher {
                check_matcher(&format!("{at}.{}", control.id), m)?;
            }
            if let Some(m) = control.feedback.and_then(|f| f.matcher) {
                check_matcher(&format!("{at}.{} feedback", control.id), m)?;
            }
            if control
                .feedback
                .is_some_and(|f| f.on_value > 127 || f.off_value > 127)
            {
                return Err(ConfigError::Validation(format!(
                    "{at}.{}: feedback values must be in 0..=127",
                    control.id
                )));
            }
        }
        if let Some(shift) = &self.shift
            && !self.controls.iter().any(|c| c.id == *shift)
        {
            return Err(ConfigError::Validation(format!(
                "{at}: shift control {shift:?} does not exist"
            )));
        }
        Ok(())
    }
}

fn is_slug(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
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
    /// Surface control this binding is attached to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<MidiControlRefConfig>,
    /// Shift layer (`0` = base).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub layer: u8,
    /// Input mode of the triggering control.
    #[serde(default, skip_serializing_if = "MidiInputModeConfig::is_absolute")]
    pub input: MidiInputModeConfig,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
const fn is_zero(v: &u8) -> bool {
    *v == 0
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
            check_matcher(&format!("midi.bindings[{idx}]"), binding.matcher)?;
            validate_action(idx, &binding.action)?;
            if binding.layer > MAX_MIDI_LAYER {
                return Err(ConfigError::Validation(format!(
                    "midi.bindings[{idx}]: layer {} out of range (expected 0..={MAX_MIDI_LAYER})",
                    binding.layer
                )));
            }
        }
        let mut seen_surfaces = HashSet::new();
        for surface in &self.surfaces {
            surface.validate()?;
            if !seen_surfaces.insert(surface.id.as_str()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate surface id {:?}",
                    surface.id
                )));
            }
        }
        Ok(())
    }
}

fn check_matcher(at: &str, matcher: MidiMatcherConfig) -> Result<()> {
    let channel = match matcher {
        MidiMatcherConfig::Cc { channel, .. }
        | MidiMatcherConfig::Note { channel, .. }
        | MidiMatcherConfig::ProgramChange { channel }
        | MidiMatcherConfig::PitchBend { channel } => channel,
    };
    if channel > 15 {
        return Err(ConfigError::Validation(format!(
            "{at}: channel {channel} out of range (expected 0..=15)"
        )));
    }
    match matcher {
        MidiMatcherConfig::Cc { controller, .. } if controller > 127 => {
            Err(ConfigError::Validation(format!(
                "{at}: controller {controller} out of range (expected 0..=127)"
            )))
        }
        MidiMatcherConfig::Note { note, .. } if note > 127 => Err(ConfigError::Validation(
            format!("{at}: note {note} out of range (expected 0..=127)"),
        )),
        MidiMatcherConfig::Cc { .. }
        | MidiMatcherConfig::Note { .. }
        | MidiMatcherConfig::ProgramChange { .. }
        | MidiMatcherConfig::PitchBend { .. } => Ok(()),
    }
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

const fn default_on_value() -> u8 {
    127
}

const fn default_row_span() -> u8 {
    1
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
const fn is_one(v: &u8) -> bool {
    *v <= 1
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
                control: Some(MidiControlRefConfig {
                    surface: "sz".to_owned(),
                    control: "fader-1".to_owned(),
                }),
                layer: 1,
                input: MidiInputModeConfig::Relative {
                    encoding: MidiRelativeEncodingConfig::BinaryOffset,
                },
            }],
            surfaces: vec![MidiSurfaceConfig {
                id: "sz".to_owned(),
                name: "SubZero MiniControl".to_owned(),
                description: None,
                port_match: Some("SZ-MINICONTROL*".to_owned()),
                device: None,
                shift: Some("shift".to_owned()),
                controls: vec![
                    MidiControlConfig {
                        id: "fader-1".to_owned(),
                        label: None,
                        kind: MidiControlKindConfig::Fader,
                        col: 0,
                        row: 2,
                        row_span: 1,
                        col_span: 1,
                        matcher: Some(MidiMatcherConfig::Cc {
                            channel: 0,
                            controller: 3,
                        }),
                        confirmed: true,
                        input: MidiInputModeConfig::Absolute,
                        feedback: None,
                    },
                    MidiControlConfig {
                        id: "shift".to_owned(),
                        label: Some("Shift".to_owned()),
                        kind: MidiControlKindConfig::Button,
                        col: 9,
                        row: 0,
                        row_span: 1,
                        col_span: 1,
                        matcher: None,
                        confirmed: false,
                        input: MidiInputModeConfig::Latching,
                        feedback: Some(MidiFeedbackConfig {
                            matcher: None,
                            on_value: 127,
                            off_value: 0,
                        }),
                    },
                ],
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
                control: None,
                layer: 0,
                input: MidiInputModeConfig::Absolute,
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
                control: None,
                layer: 0,
                input: MidiInputModeConfig::Absolute,
            }],
            ..MidiConfig::default()
        };
        assert!(matches!(bad_cc.validate(), Err(ConfigError::Validation(_))));
    }

    #[test]
    fn surface_validation_rejects_bad_ids_and_dangling_shift() {
        let base = MidiSurfaceConfig {
            id: "pad".to_owned(),
            name: "Pad".to_owned(),
            description: None,
            port_match: None,
            device: None,
            shift: None,
            controls: Vec::new(),
        };
        base.validate().unwrap();
        let bad_id = MidiSurfaceConfig {
            id: "Not A Slug".to_owned(),
            ..base.clone()
        };
        assert!(bad_id.validate().is_err());
        let dangling = MidiSurfaceConfig {
            shift: Some("nope".to_owned()),
            ..base.clone()
        };
        assert!(dangling.validate().is_err());
        let dup = MidiConfig {
            surfaces: vec![base.clone(), base],
            ..MidiConfig::default()
        };
        assert!(dup.validate().is_err());
    }

    #[test]
    fn legacy_midi_toml_without_surfaces_still_loads() {
        let raw = r#"
enabled_ports = ["X"]
idle_deadband = 2

[[bindings]]
id = "midi-1"
matcher = { type = "cc", channel = 0, controller = 7 }
action = { type = "undo" }
"#;
        let cfg: MidiConfig = toml::from_str(raw).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.surfaces.len(), 0);
        assert_eq!(cfg.bindings[0].layer, 0);
    }
}
