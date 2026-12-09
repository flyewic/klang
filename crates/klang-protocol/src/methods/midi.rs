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
    ///
    /// For a binding attached to a surface control (`control`), this mirrors the control's
    /// learned matcher and is rewritten whenever the control is re-learned.
    pub matcher: MidiMatcher,
    /// Action executed when triggered.
    pub action: MidiAction,
    /// Surface control this binding is attached to, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<MidiControlRef>,
    /// Shift layer this binding is active on (`0` = base layer, `1` = while shift is held).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub layer: u8,
    /// How the triggering control reports its value (mirrors the surface control).
    #[serde(default, skip_serializing_if = "MidiInputMode::is_absolute")]
    pub input: MidiInputMode,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
const fn is_zero(v: &u8) -> bool {
    *v == 0
}

/// Highest shift layer index a binding may use (`0` = base, `1` = shift held).
pub const MAX_MIDI_LAYER: u8 = 1;

/// Encoding of a relative (endless) encoder's increment messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MidiRelativeEncoding {
    /// `1..=63` step up, `127..=65` step down (two's complement, the most common).
    #[default]
    TwosComplement,
    /// `65..=127` step up, `63..=0` step down (centered on 64).
    BinaryOffset,
    /// `1..=63` step up, `65..=127` step down by `value - 64` (bit 6 is the sign).
    SignedBit,
}

impl MidiRelativeEncoding {
    /// Decodes a 7-bit relative value into a signed tick count (`0` for a neutral value).
    pub fn decode(self, value: u8) -> i8 {
        let v = i16::from(value & 0x7F);
        let ticks = match self {
            Self::TwosComplement => {
                if v >= 64 {
                    v - 128
                } else {
                    v
                }
            }
            Self::BinaryOffset => v - 64,
            Self::SignedBit => {
                if v >= 64 {
                    -(v - 64)
                } else {
                    v
                }
            }
        };
        i8::try_from(ticks).unwrap_or(0)
    }
}

/// How a physical control reports its position or state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MidiInputMode {
    /// Absolute position (faders, pots) or press/release (momentary buttons).
    #[default]
    Absolute,
    /// A button that latches in hardware: one press sends "on", the next sends "off". Every
    /// message counts as a press.
    Latching,
    /// An endless encoder sending increments.
    Relative {
        /// Increment encoding.
        encoding: MidiRelativeEncoding,
    },
}

impl MidiInputMode {
    /// Whether this is the default absolute mode.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde skip_serializing_if passes a reference"
    )]
    pub const fn is_absolute(&self) -> bool {
        matches!(self, Self::Absolute)
    }
}

/// Physical shape of a control on a surface drawing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MidiControlKind {
    /// Linear fader.
    #[default]
    Fader,
    /// Rotary potentiometer with end stops.
    Knob,
    /// Endless rotary encoder.
    Encoder,
    /// Push button.
    Button,
    /// Velocity pad.
    Pad,
}

impl MidiControlKind {
    /// Whether the control drives continuous parameters (gain, pan).
    pub const fn is_continuous(self) -> bool {
        matches!(self, Self::Fader | Self::Knob | Self::Encoder)
    }

    /// Human-readable kind name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fader => "Fader",
            Self::Knob => "Knob",
            Self::Encoder => "Encoder",
            Self::Button => "Button",
            Self::Pad => "Pad",
        }
    }
}

/// Reference to one control on one surface.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct MidiControlRef {
    /// Surface ID.
    pub surface: String,
    /// Control ID within the surface.
    pub control: String,
}

/// MIDI output sent back to a control so its LED, ring, or motor follows Klang's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct MidiFeedback {
    /// Message to send (`None` echoes the control's own input matcher).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<MidiMatcher>,
    /// Value sent for "on" (default `127`).
    #[serde(default = "default_on_value")]
    pub on_value: u8,
    /// Value sent for "off" (default `0`).
    #[serde(default)]
    pub off_value: u8,
}

impl Default for MidiFeedback {
    fn default() -> Self {
        Self {
            matcher: None,
            on_value: 127,
            off_value: 0,
        }
    }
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

/// One physical control on a [`MidiSurface`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiControl {
    /// Control ID, unique within its surface (e.g. `"fader-3"`).
    pub id: String,
    /// Optional label printed on the drawing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Physical shape.
    pub kind: MidiControlKind,
    /// Grid column on the drawing (channel strip index for strip controls).
    pub col: u8,
    /// Grid row on the drawing.
    pub row: u8,
    /// Number of vertical grid rows this control spans (default `1`; e.g. `3` for a fader
    /// sitting alongside stacked S/M/R buttons on a Korg nanoKONTROL2).
    #[serde(default = "default_row_span", skip_serializing_if = "is_one")]
    pub row_span: u8,
    /// Number of horizontal grid columns this control spans (default `1`; e.g. `3` for a
    /// horizontal A/B crossfader on a SubZero MiniControl).
    #[serde(default = "default_row_span", skip_serializing_if = "is_one")]
    pub col_span: u8,
    /// Learned (or template-guessed) MIDI message, `None` until learned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<MidiMatcher>,
    /// Whether `matcher` was confirmed by moving the control (template guesses start `false`).
    #[serde(default)]
    pub confirmed: bool,
    /// How the control reports its value.
    #[serde(default, skip_serializing_if = "MidiInputMode::is_absolute")]
    pub input: MidiInputMode,
    /// Optional LED/ring/motor feedback output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<MidiFeedback>,
}

/// A hardware controller described as a drawing of named controls.
///
/// Surfaces separate what the hardware *is* (learned once) from what it *does* (bindings that
/// reference its controls through [`MidiControlRef`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiSurface {
    /// Stable surface ID (lowercase slug).
    pub id: String,
    /// Display name (e.g. `"Korg nanoKONTROL2"`).
    pub name: String,
    /// Case-insensitive glob (`*` wildcard) matched against MIDI port names to recognise this
    /// controller on hotplug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_match: Option<String>,
    /// Concrete MIDI port name this surface listens to (`None` = any enabled port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Control ID of the button that switches to layer 1 while held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<String>,
    /// Physical controls.
    #[serde(default)]
    pub controls: Vec<MidiControl>,
}

impl MidiSurface {
    /// Looks up a control by ID.
    pub fn control(&self, id: &str) -> Option<&MidiControl> {
        self.controls.iter().find(|c| c.id == id)
    }
}

/// Matches `name` against a case-insensitive glob where `*` matches any run of characters.
pub fn port_glob_matches(pattern: &str, name: &str) -> bool {
    let pattern = pattern.to_lowercase();
    let name = name.to_lowercase();
    let parts: Vec<&str> = pattern.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else {
        return pattern == name;
    };
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    for part in middle {
        match rest.split_once(part) {
            Some((_, after)) => rest = after,
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// A built-in surface layout offered when setting up a controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiSurfaceTemplate {
    /// Template slug.
    pub id: String,
    /// Controller name.
    pub name: String,
    /// Short description of the layout.
    pub description: String,
    /// The layout, with guessed (unconfirmed) matchers.
    pub surface: MidiSurface,
}

/// A control detected by moving it during a capture session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiDetectedControl {
    /// Learned MIDI message.
    pub matcher: MidiMatcher,
    /// Detected physical kind.
    pub kind: MidiControlKind,
    /// Detected input mode.
    pub input: MidiInputMode,
}

/// What an active capture session is filling in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiCaptureState {
    /// Surface being learned.
    pub surface_id: String,
    /// Control waiting to be moved; `None` in discover mode, where every newly moved control
    /// is added to the surface and laid out automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
}

/// The most recent control captured by a capture session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiCaptureEvent {
    /// Monotonic sequence number (increments on every capture).
    pub seq: u64,
    /// Surface ID.
    pub surface_id: String,
    /// Control that received the capture.
    pub control_id: String,
    /// What was detected.
    pub detected: MidiDetectedControl,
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
    /// Configured controller surfaces.
    #[serde(default)]
    pub surfaces: Vec<MidiSurface>,
    /// Built-in surface layouts for setting up a new controller.
    #[serde(default)]
    pub surface_templates: Vec<MidiSurfaceTemplate>,
    /// Active surface capture session (walk-the-board or discover), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<MidiCaptureState>,
    /// Most recent capture result, for clients that auto-advance through a surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_capture: Option<MidiCaptureEvent>,
    /// Currently active shift layer (`0` = base).
    #[serde(default)]
    pub layer: u8,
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

/// Parameters identifying a surface by ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiSurfaceIdParams {
    /// Surface ID.
    pub id: String,
}

/// Parameters for `midi.capture_start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartMidiCaptureParams {
    /// Surface to learn into.
    pub surface_id: String,
    /// Control to learn; `None` starts discover mode (move everything, Klang lays it out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
}

/// One control assignment in `midi.assign_controls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MidiControlAssignment {
    /// Surface ID.
    pub surface_id: String,
    /// Control ID.
    pub control_id: String,
    /// Shift layer (`0` = base).
    #[serde(default)]
    pub layer: u8,
    /// Action to assign; `None` clears the control on this layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MidiAction>,
}

/// Parameters for `midi.assign_controls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AssignMidiControlsParams {
    /// Assignments applied in order; each replaces the control's bindings on its layer.
    pub assignments: Vec<MidiControlAssignment>,
}

/// Portable surface file contents (`midi.export_surface` result, `midi.import_surface` input).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiSurfaceFile {
    /// TOML text of a standalone surface file.
    pub toml: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(clippy::too_many_lines, reason = "one literal of every surface type")]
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
                    control: Some(MidiControlRef {
                        surface: "sz".to_owned(),
                        control: "fader-1".to_owned(),
                    }),
                    layer: 0,
                    input: MidiInputMode::Absolute,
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
                    control: None,
                    layer: 1,
                    input: MidiInputMode::Latching,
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
            surfaces: vec![MidiSurface {
                id: "sz".to_owned(),
                name: "SubZero MiniControl".to_owned(),
                port_match: Some("SZ-MINICONTROL*".to_owned()),
                device: None,
                shift: Some("shift".to_owned()),
                controls: vec![MidiControl {
                    id: "knob-1".to_owned(),
                    label: None,
                    kind: MidiControlKind::Encoder,
                    col: 0,
                    row: 0,
                    row_span: 1,
                    col_span: 1,
                    matcher: Some(MidiMatcher::Cc {
                        channel: 0,
                        controller: 14,
                    }),
                    confirmed: true,
                    input: MidiInputMode::Relative {
                        encoding: MidiRelativeEncoding::BinaryOffset,
                    },
                    feedback: Some(MidiFeedback::default()),
                }],
            }],
            surface_templates: Vec::new(),
            capture: Some(MidiCaptureState {
                surface_id: "sz".to_owned(),
                control_id: None,
            }),
            last_capture: None,
            layer: 1,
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

    #[test]
    fn legacy_binding_json_defaults_new_fields() {
        let raw = r#"{"id":"midi-1","matcher":{"type":"cc","channel":0,"controller":7},"action":{"type":"undo"}}"#;
        let b: MidiBinding = serde_json::from_str(raw).unwrap();
        assert_eq!(b.control, None);
        assert_eq!(b.layer, 0);
        assert_eq!(b.input, MidiInputMode::Absolute);
        let back = serde_json::to_string(&b).unwrap();
        assert!(!back.contains("layer"));
        assert!(!back.contains("input"));
    }

    #[test]
    fn relative_encodings_decode_signed_ticks() {
        use MidiRelativeEncoding::{BinaryOffset, SignedBit, TwosComplement};
        assert_eq!(TwosComplement.decode(1), 1);
        assert_eq!(TwosComplement.decode(127), -1);
        assert_eq!(TwosComplement.decode(125), -3);
        assert_eq!(BinaryOffset.decode(65), 1);
        assert_eq!(BinaryOffset.decode(63), -1);
        assert_eq!(BinaryOffset.decode(64), 0);
        assert_eq!(SignedBit.decode(3), 3);
        assert_eq!(SignedBit.decode(65), -1);
    }

    #[test]
    fn port_globs_match_case_insensitively() {
        assert!(port_glob_matches("nanoKONTROL2*", "nanoKONTROL2 MIDI 1"));
        assert!(port_glob_matches(
            "*kontrol2*",
            "NANOKONTROL2 · nanoKONTROL2 _ CTRL"
        ));
        assert!(port_glob_matches(
            "SZ-MINICONTROL MIDI 1",
            "sz-minicontrol midi 1"
        ));
        assert!(!port_glob_matches("nano*", "SZ-MINICONTROL"));
        assert!(!port_glob_matches("a*a", "a"));
        assert!(port_glob_matches("*", "anything"));
    }
}
