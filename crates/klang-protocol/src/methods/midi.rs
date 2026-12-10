//! RPC payloads for the `midi.*` namespace (MIDI device management, mappings, and MIDI Learn).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Identifies a specific MIDI control input independently of its current value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MidiMatcher {
    /// Control Change on a specific channel (`0..=15`) and controller (`0..=127`).
    Cc {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
        /// CC controller number (`0..=127`).
        controller: u8,
    },
    /// Note On / Note Off on a specific channel (`0..=15`) and note (`0..=127`).
    Note {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
        /// MIDI note number (`0..=127`).
        note: u8,
    },
    /// Program Change on a specific channel (`0..=15`).
    ProgramChange {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
    },
    /// 14-bit Pitch Bend on a specific channel (`0..=15`).
    PitchBend {
        /// Zero-indexed MIDI channel (`0..=15`).
        channel: u8,
    },
}

impl MidiMatcher {
    /// Returns a human-readable label with 1-based MIDI channel numbering (e.g. `"CC 7 · ch 1"`).
    pub fn display_label(self) -> String {
        match self {
            Self::Cc {
                channel,
                controller,
            } => format!("CC {controller} · ch {}", u16::from(channel) + 1),
            Self::Note { channel, note } => {
                format!("Note {note} · ch {}", u16::from(channel) + 1)
            }
            Self::ProgramChange { channel } => {
                format!("Program · ch {}", u16::from(channel) + 1)
            }
            Self::PitchBend { channel } => {
                format!("Pitch Bend · ch {}", u16::from(channel) + 1)
            }
        }
    }
}

/// Strategy for reconciling non-motorized physical fader positions with software state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MidiTakeover {
    /// Ignore incoming fader events until the physical fader crosses the current software value.
    #[default]
    Pickup,
    /// Jump immediately to the physical fader position on every movement.
    Immediate,
}

/// Mapping curve from normalized `0.0..=1.0` MIDI values to gain in decibels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MidiTaper {
    /// Smooth perceptual audio fader taper with fine resolution near 0 dB.
    #[default]
    AudioDb,
    /// Linear interpolation between `min_db` and `max_db`.
    Linear,
}

/// Behavior for a discrete MIDI button binding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MidiButtonMode {
    /// Toggles on rising edge (`CC >= 64` or `NoteOn`).
    #[default]
    Toggle,
    /// Active while pressed, inactive on release (e.g. push-to-talk or momentary mute).
    Momentary,
    /// Fires a one-shot action on rising edge.
    Trigger,
}

/// Target action executed by `klangd` when a MIDI binding fires.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MidiAction {
    /// Continuous fader gain on a virtual strip ID or hardware node ID/name.
    Gain {
        /// Target virtual ID, PipeWire node name, or numeric node ID.
        target: String,
        /// Minimum gain in dB (default `-60.0`).
        #[serde(default = "default_min_db")]
        min_db: f32,
        /// Maximum gain in dB (default `6.0`).
        #[serde(default = "default_max_db")]
        max_db: f32,
        /// Gain taper curve.
        #[serde(default)]
        taper: MidiTaper,
        /// Soft-takeover mode for non-motorized faders.
        #[serde(default)]
        takeover: MidiTakeover,
    },
    /// Continuous stereo balance pan (`-1.0..=1.0`) on a virtual strip.
    Pan {
        /// Target virtual strip ID.
        target: String,
        /// Soft-takeover mode.
        #[serde(default)]
        takeover: MidiTakeover,
    },
    /// Mute control on a virtual strip or hardware node.
    Mute {
        /// Target virtual ID, PipeWire node name, or numeric node ID.
        target: String,
        /// Button behavior (`toggle` or `momentary`).
        #[serde(default)]
        mode: MidiButtonMode,
    },
    /// Solo control on a virtual strip.
    Solo {
        /// Target virtual strip ID.
        target: String,
        /// Button behavior (`toggle` or `momentary`).
        #[serde(default)]
        mode: MidiButtonMode,
    },
    /// Mono sum control on a virtual strip.
    Mono {
        /// Target virtual strip ID.
        target: String,
        /// Button behavior (`toggle` or `momentary`).
        #[serde(default)]
        mode: MidiButtonMode,
    },
    /// Bypass control for a node's DSP chain or a specific effect slot.
    DspBypass {
        /// Target virtual ID or hardware device `node.name`.
        target: String,
        /// Optional slot ID (`None` toggles the entire chain).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot_id: Option<String>,
        /// Button behavior (`toggle` or `momentary`).
        #[serde(default)]
        mode: MidiButtonMode,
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
        /// Soft-takeover mode.
        #[serde(default)]
        takeover: MidiTakeover,
    },
    /// Load a named Klang topology profile.
    LoadProfile {
        /// Profile name.
        name: String,
    },
    /// Undo the most recent transaction.
    Undo,
    /// Redo the most recently undone transaction.
    Redo,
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

/// One persistent MIDI binding stored in `midi.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MidiBinding {
    /// Stable unique binding identifier (e.g. `"midi-1"`).
    pub id: String,
    /// Optional human-readable description shown in the mappings table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether this binding is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional MIDI port display name filter (`None` matches any enabled device).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// MIDI message selector that triggers this binding.
    pub matcher: MidiMatcher,
    /// Action executed when triggered.
    pub action: MidiAction,
}

/// Discovered ALSA MIDI input port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiPortInfo {
    /// Port address identifier (e.g. `"20:0"`).
    pub id: String,
    /// Human-readable port display name (e.g. `"SZ-MINICONTROL MIDI 1"`).
    pub name: String,
    /// Whether the MIDI service (`klang-control`) is currently listening to this port.
    pub enabled: bool,
}

/// Most recent MIDI input event received on an enabled port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiInputSummary {
    /// Source port ID (e.g. `"20:0"`).
    pub port_id: String,
    /// Source port display name.
    pub port_name: String,
    /// Decoded control matcher.
    pub matcher: MidiMatcher,
    /// Raw control value (`0..=127` for CC/Note/Program, `-8192..=8191` for PitchBend).
    pub value: i16,
    /// Human-readable activity string (e.g. `"CC 7 · ch 1 = 96"`).
    pub summary: String,
    /// Binding ID triggered by this input, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_binding_id: Option<String>,
}

/// Active interactive MIDI Learn session state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MidiLearnState {
    /// Existing binding ID being re-learned, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    /// Action for a newly created binding when `binding_id` is `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MidiAction>,
}

/// Metadata for a built-in hardware controller preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiPresetInfo {
    /// Preset slug identifier (e.g. `"sz-minicontrol"`).
    pub id: String,
    /// Human-readable controller name (e.g. `"SubZero MiniControl"`).
    pub name: String,
    /// Short description of the preset layout.
    pub description: String,
}

/// Complete live MIDI subsystem snapshot returned by `midi.state` and mutation RPCs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MidiState {
    /// Whether the ALSA MIDI sequencer is available in the MIDI service (`klang-control`).
    pub available: bool,
    /// Idle ADC jitter deadband in 7-bit MIDI ticks (`0..=16`).
    pub idle_deadband: u8,
    /// Discovered MIDI input ports and their connection state.
    #[serde(default)]
    pub ports: Vec<MidiPortInfo>,
    /// Configured MIDI bindings.
    #[serde(default)]
    pub bindings: Vec<MidiBinding>,
    /// Active MIDI Learn session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learning: Option<MidiLearnState>,
    /// Most recent incoming MIDI message observed on an enabled port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input: Option<MidiInputSummary>,
    /// Built-in controller presets available via `midi.load_preset`.
    #[serde(default)]
    pub presets: Vec<MidiPresetInfo>,
}

/// Parameters for `midi.set_port_enabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetMidiPortParams {
    /// Port ID (e.g. `"20:0"`) or port display name.
    pub port_id: String,
    /// Whether to listen to this MIDI port and remember it across restarts.
    pub enabled: bool,
}

/// Parameters for `midi.add_binding`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AddMidiBindingParams {
    /// Optional human-readable label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether this binding starts enabled (default `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional MIDI port display name filter (`None` matches any enabled device).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// MIDI message selector.
    pub matcher: MidiMatcher,
    /// Target action.
    pub action: MidiAction,
}

/// Parameters identifying a single MIDI binding by ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiBindingIdParams {
    /// Binding ID.
    pub id: String,
}

/// Parameters for `midi.learn_start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StartMidiLearnParams {
    /// Re-learn the MIDI matcher of an existing binding ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    /// Learn a brand-new binding for this action (used when `binding_id` is `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MidiAction>,
}

/// Parameters for `midi.set_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetMidiConfigParams {
    /// Optional idle ADC jitter deadband in 7-bit ticks (`0..=16`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_deadband: Option<u8>,
}

/// Parameters for `midi.load_preset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoadMidiPresetParams {
    /// Built-in preset ID (e.g. `"sz-minicontrol"`).
    pub preset: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_state_and_binding_json_roundtrip() {
        let state = MidiState {
            available: true,
            idle_deadband: 2,
            ports: vec![MidiPortInfo {
                id: "20:0".to_owned(),
                name: "SZ-MINICONTROL MIDI 1".to_owned(),
                enabled: true,
            }],
            bindings: vec![
                MidiBinding {
                    id: "midi-1".to_owned(),
                    label: Some("Mic Fader".to_owned()),
                    enabled: true,
                    device: Some("SZ-MINICONTROL MIDI 1".to_owned()),
                    matcher: MidiMatcher::Cc {
                        channel: 0,
                        controller: 3,
                    },
                    action: MidiAction::Gain {
                        target: "mic".to_owned(),
                        min_db: -60.0,
                        max_db: 6.0,
                        taper: MidiTaper::AudioDb,
                        takeover: MidiTakeover::Pickup,
                    },
                },
                MidiBinding {
                    id: "midi-2".to_owned(),
                    label: None,
                    enabled: true,
                    device: None,
                    matcher: MidiMatcher::Note {
                        channel: 0,
                        note: 36,
                    },
                    action: MidiAction::Mute {
                        target: "mic".to_owned(),
                        mode: MidiButtonMode::Toggle,
                    },
                },
            ],
            learning: Some(MidiLearnState {
                binding_id: Some("midi-1".to_owned()),
                action: None,
            }),
            last_input: Some(MidiInputSummary {
                port_id: "20:0".to_owned(),
                port_name: "SZ-MINICONTROL MIDI 1".to_owned(),
                matcher: MidiMatcher::Cc {
                    channel: 0,
                    controller: 3,
                },
                value: 96,
                summary: "CC 3 · ch 1 = 96".to_owned(),
                matched_binding_id: Some("midi-1".to_owned()),
            }),
            presets: vec![MidiPresetInfo {
                id: "sz-minicontrol".to_owned(),
                name: "SubZero MiniControl".to_owned(),
                description: "9 faders, 9 knobs, and 9 buttons".to_owned(),
            }],
        };

        let encoded = serde_json::to_string(&state).unwrap();
        assert!(encoded.contains("\"type\":\"cc\""));
        assert!(encoded.contains("\"type\":\"gain\""));
        let decoded: MidiState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, state);
        assert_eq!(
            MidiMatcher::Cc {
                channel: 0,
                controller: 7,
            }
            .display_label(),
            "CC 7 · ch 1"
        );
    }
}
