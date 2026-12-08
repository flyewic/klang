//! RPC payloads for the `dsp.*` namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{Decibels, ToggleAction};

/// Biquad filter shape for Parametric EQ bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EqFilterKind {
    /// Peaking EQ (`PK`).
    Peaking,
    /// Low-shelf (`LSC`).
    LowShelf,
    /// High-shelf (`HSC`).
    HighShelf,
    /// Low-pass (`LP`).
    LowPass,
    /// High-pass (`HP`).
    HighPass,
    /// Band-pass (`BP`).
    BandPass,
    /// Notch (`NO`).
    Notch,
}

/// Single band in a Parametric EQ chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EqBand {
    /// Whether this band is active.
    pub enabled: bool,
    /// Biquad filter shape.
    pub kind: EqFilterKind,
    /// Center or corner frequency in Hz.
    pub freq_hz: f32,
    /// Band gain in dB (unused for HP/LP/BP/Notch).
    pub gain_db: Decibels,
    /// Quality factor (`Q`).
    pub q: f32,
}

/// Built-in inline DSP effect configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DspEffectParams {
    /// AutoEQ-compatible N-band Parametric EQ.
    ParametricEq {
        /// Global preamp trim in dB.
        preamp_db: Decibels,
        /// Ordered filter bands.
        bands: Vec<EqBand>,
    },
    /// Speech noise suppression (RNNoise).
    NoiseSuppression {
        /// Voice activity threshold (`0.0..=1.0`).
        vad_threshold: f32,
        /// Wet/dry mix (`0.0..=1.0`).
        mix: f32,
    },
    /// Noise gate / downward expander.
    NoiseGate {
        /// Gate threshold in dB.
        threshold_db: Decibels,
        /// Expansion ratio (`1.0..=20.0`).
        ratio: f32,
        /// Attack time in ms.
        attack_ms: f32,
        /// Hold time in ms.
        hold_ms: f32,
        /// Release time in ms.
        release_ms: f32,
    },
    /// Dynamic range compressor.
    Compressor {
        /// Compression threshold in dB.
        threshold_db: Decibels,
        /// Compression ratio (`1.0..=20.0`).
        ratio: f32,
        /// Soft knee width in dB.
        knee_db: f32,
        /// Attack time in ms.
        attack_ms: f32,
        /// Release time in ms.
        release_ms: f32,
        /// Makeup gain in dB.
        makeup_db: Decibels,
    },
    /// Brickwall output limiter.
    Limiter {
        /// Output ceiling in dBFS.
        ceiling_db: Decibels,
        /// Release time in ms.
        release_ms: f32,
    },
    /// Split-band vocal de-esser.
    DeEsser {
        /// Sibilance detector center frequency in Hz.
        freq_hz: f32,
        /// Detection threshold in dBFS.
        threshold_db: Decibels,
        /// Attenuation ratio (`1.0..=12.0`).
        ratio: f32,
        /// Maximum attenuation depth in dB.
        max_reduction_db: f32,
    },
}

/// One effect slot in a node's ordered inline DSP chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DspSlot {
    /// Stable slot identifier within the node's chain.
    pub slot_id: String,
    /// Whether this effect is bypassed.
    pub bypassed: bool,
    /// Effect parameters.
    pub effect: DspEffectParams,
}

/// Parameters for `dsp.get_chain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TargetNodeParams {
    /// Klang virtual node logical ID.
    pub target: String,
}

/// Parameters for `dsp.add_effect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AddEffectParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Effect parameters to append or insert.
    pub effect: DspEffectParams,
    /// Optional zero-based insertion index (appends to end when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
}

/// Parameters for `dsp.update_effect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateEffectParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Effect slot ID to update.
    pub slot_id: String,
    /// Replacement effect parameters.
    pub effect: DspEffectParams,
}

/// Parameters for `dsp.set_bypass`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetBypassParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Optional slot ID; when `None`, toggles bypass for the entire node chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    /// Enable, disable, or toggle bypass.
    pub action: ToggleAction,
}

/// Parameters for `dsp.reorder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReorderEffectsParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Desired ordered list of existing `slot_id`s.
    pub slot_ids: Vec<String>,
}

/// Parameters for `dsp.remove_effect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveEffectParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Effect slot ID to remove.
    pub slot_id: String,
}

/// Parameters for `dsp.import_autoeq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportAutoEqParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Raw EqualizerAPO / AutoEQ `.txt` file contents.
    pub contents: String,
}

/// Parameters for `dsp.presets.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListPresetsParams {
    /// Optional effect type filter (e.g. `"parametric_eq"`, `"compressor"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
}

/// Parameters for `dsp.presets.load`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoadPresetParams {
    /// Target Klang virtual node logical ID.
    pub target: String,
    /// Effect type identifier (e.g. `"parametric_eq"`, `"compressor"`).
    pub effect: String,
    /// Preset name (stem of `<name>.toml`).
    pub name: String,
}

/// Parameters for `dsp.presets.save`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavePresetParams {
    /// Effect type identifier (e.g. `"parametric_eq"`).
    pub effect: String,
    /// Preset name to save.
    pub name: String,
    /// Effect parameters to persist.
    pub params: DspEffectParams,
}
