//! RPC payloads for the `dsp.*` namespace.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{Decibels, ToggleAction};

/// Native real-time DSP plugin format (Tier 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DspPluginFormat {
    /// CLAP (`*.clap`) plugin.
    Clap,
    /// LV2 (`*.lv2`) plugin bundle.
    Lv2,
}

/// Discovered native CLAP or LV2 plugin metadata returned by `dsp.plugins.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DspPluginInfo {
    /// Stable plugin identifier (CLAP ID or LV2 URI).
    pub id: String,
    /// Human-readable plugin display name.
    pub name: String,
    /// Native plugin format (`clap` or `lv2`).
    pub format: DspPluginFormat,
    /// Filesystem path to the plugin binary or bundle directory.
    pub bundle_path: String,
    /// Optional vendor name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// Optional plugin version string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Parameters for `dsp.plugins.params`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DspPluginParamsRequest {
    /// Native plugin format (`clap` or `lv2`).
    pub format: DspPluginFormat,
    /// Stable plugin identifier (CLAP ID or LV2 URI).
    pub plugin_id: String,
}

/// Exposed parameter metadata for a Tier 3 CLAP or LV2 plugin (`dsp.plugins.params`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DspPluginParamInfo {
    /// Stable parameter identifier (CLAP numeric ID string or LV2 control port symbol).
    pub id: String,
    /// Human-readable parameter label.
    pub name: String,
    /// Minimum allowed value.
    pub min: f32,
    /// Maximum allowed value.
    pub max: f32,
    /// Default value reported by the plugin.
    pub default: f32,
    /// Current value reported by the plugin.
    pub current: f32,
    /// Whether the parameter behaves as an on/off toggle.
    pub is_toggle: bool,
    /// Whether the parameter steps in integer increments.
    pub is_stepped: bool,
    /// Optional unit label (e.g. `"dB"`, `"Hz"`, `"ms"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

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

/// Channel target for a single Parametric EQ band.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EqChannel {
    /// Apply to both left and right channels (stereo linked).
    #[default]
    Both,
    /// Apply to the left channel only.
    Left,
    /// Apply to the right channel only.
    Right,
}

/// Waveform type for [`DspEffectParams::SignalGenerator`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TestSignalKind {
    /// -3 dB/oct pink noise.
    #[default]
    PinkNoise,
    /// Uniform-spectrum white noise.
    WhiteNoise,
    /// Pure sine wave at `freq_hz`.
    Sine,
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
    /// Channel target (`both`, `left`, or `right`; defaults to `both`).
    #[serde(default)]
    pub channel: EqChannel,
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
    /// BS2B headphone crossfeed network.
    Crossfeed {
        /// Low-pass crossfeed cutoff frequency in Hz (`300.0..=2000.0`).
        fcut_hz: f32,
        /// Low-frequency crossfeed level in dB (`1.0..=15.0`).
        feed_db: f32,
    },
    /// Stereo utility (Mid/Side width, channel swap, polarity invert).
    StereoTools {
        /// Mid/Side stereo width (`0.0` mono .. `1.0` unity .. `2.0` wide).
        width: f32,
        /// Swap left and right channels.
        #[serde(default)]
        swap_channels: bool,
        /// Invert left channel polarity.
        #[serde(default)]
        invert_left: bool,
        /// Invert right channel polarity.
        #[serde(default)]
        invert_right: bool,
    },
    /// Built-in test signal generator (pink noise, white noise, or sine wave).
    SignalGenerator {
        /// Waveform kind (`pink_noise`, `white_noise`, `sine`).
        #[serde(default)]
        kind: TestSignalKind,
        /// Sine frequency in Hz (`20.0..=20000.0`).
        freq_hz: f32,
        /// Output level in dBFS (`-60.0..=-3.0`).
        level_db: Decibels,
        /// Channel target (`both`, `left`, or `right`).
        #[serde(default)]
        channel: EqChannel,
    },
    /// ITU-R BS.1770 / EBU R128 K-weighted automatic loudness normalizer.
    Loudness {
        /// Target loudness in LUFS (`-36.0..=-6.0`).
        target_lufs: f32,
        /// Maximum positive boost in dB (`0.0..=18.0`).
        max_boost_db: f32,
    },
    /// 3-band Linkwitz-Riley (LR4) multiband compressor.
    MultibandCompressor {
        /// Low/mid crossover frequency in Hz (`60.0..=1000.0`).
        low_crossover_hz: f32,
        /// Mid/high crossover frequency in Hz (`1000.0..=12000.0`).
        high_crossover_hz: f32,
        /// Compression threshold in dBFS (`-60.0..=0.0`).
        threshold_db: Decibels,
        /// Compression ratio (`1.0..=20.0`).
        ratio: f32,
        /// Output makeup gain in dB (`-12.0..=24.0`).
        makeup_db: Decibels,
    },
    /// Uniform partitioned FFT convolver loading a `.wav` or `.irs` impulse response.
    Convolver {
        /// Filesystem path to the `.wav` or `.irs` impulse response file.
        ir_path: String,
        /// Wet IR gain trim in dB (`-24.0..=24.0`).
        gain_db: Decibels,
        /// Wet/dry mix (`0.0..=1.0`).
        mix: f32,
    },
    /// Cross-node sidechain ducker attenuated by another node's post-chain envelope.
    SidechainDucker {
        /// Logical virtual node ID or hardware device `node.name` whose level triggers ducking.
        key_target: String,
        /// Trigger threshold in dBFS (`-60.0..=0.0`).
        threshold_db: Decibels,
        /// Ducking attenuation depth in dB (`-48.0..=0.0`).
        reduction_db: Decibels,
        /// Attack time in ms (`1.0..=200.0`).
        attack_ms: f32,
        /// Release time in ms (`20.0..=2000.0`).
        release_ms: f32,
    },
    /// Linkwitz-Riley 4th-order (LR4, 24 dB/oct) 2-way active crossover (splits ch 0..2 into
    /// low ch 0..2 and high ch 2..4 on 4..=8 channel nodes; re-sums with trims on stereo nodes).
    Crossover {
        /// Crossover frequency in Hz (`40.0..=16000.0`).
        crossover_hz: f32,
        /// Low-band output gain in dB (`-24.0..=12.0`).
        low_gain_db: Decibels,
        /// High-band output gain in dB (`-24.0..=12.0`).
        high_gain_db: Decibels,
        /// Invert high-band polarity.
        #[serde(default)]
        invert_high: bool,
    },
    /// Tier 3 external native DSP plugin (CLAP or LV2) with serializable state.
    External {
        /// Stable plugin identifier (CLAP ID or LV2 URI).
        plugin_id: String,
        /// Native plugin format (`clap` or `lv2`).
        format: DspPluginFormat,
        /// Named parameter overrides.
        #[serde(default)]
        parameters: BTreeMap<String, f32>,
        /// Optional opaque base64-encoded plugin state blob.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state_blob_b64: Option<String>,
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
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
    pub target: String,
}

/// Parameters for `dsp.add_effect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AddEffectParams {
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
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
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
    pub target: String,
    /// Effect slot ID to update.
    pub slot_id: String,
    /// Replacement effect parameters.
    pub effect: DspEffectParams,
}

/// Parameters for `dsp.set_bypass`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetBypassParams {
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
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
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
    pub target: String,
    /// Desired ordered list of existing `slot_id`s.
    pub slot_ids: Vec<String>,
}

/// Parameters for `dsp.remove_effect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveEffectParams {
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
    pub target: String,
    /// Effect slot ID to remove.
    pub slot_id: String,
}

/// Parameters for `dsp.import_autoeq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportAutoEqParams {
    /// Klang virtual node logical ID, or a hardware sink/source (device FX) by PipeWire
    /// `node.name` or numeric node ID.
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

/// Summary of a saved whole-chain DSP preset returned by `dsp.chains.list` / `dsp.chains.save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChainPresetSummary {
    /// Preset slug name (stem of `chains/<name>.toml`).
    pub name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Number of DSP slots in the preset.
    pub slot_count: usize,
}

/// Parameters for `dsp.chains.save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveChainPresetParams {
    /// Source Klang virtual node logical ID, or hardware sink/source by `node.name` or numeric ID.
    pub target: String,
    /// Preset slug name to save under `chains/<name>.toml`.
    pub name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Parameters for `dsp.chains.load`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoadChainPresetParams {
    /// Target Klang virtual node logical ID, or hardware sink/source by `node.name` or numeric ID.
    pub target: String,
    /// Saved chain preset name to apply.
    pub name: String,
}

/// Parameters for `dsp.chains.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChainPresetNameParams {
    /// Saved chain preset name to delete.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_dsp_plugin_wire_types_json_roundtrip() {
        let info = DspPluginInfo {
            id: "clap:MySynth".to_owned(),
            name: "MySynth".to_owned(),
            format: DspPluginFormat::Clap,
            bundle_path: "/usr/lib/clap/MySynth.clap".to_owned(),
            vendor: Some("VendorA".to_owned()),
            version: Some("1.0.0".to_owned()),
        };
        let encoded = serde_json::to_string(&info).unwrap();
        assert!(encoded.contains("\"clap\""));
        assert_eq!(
            serde_json::from_str::<DspPluginInfo>(&encoded).unwrap(),
            info
        );

        let mut params = BTreeMap::new();
        params.insert("mix".to_owned(), 0.5_f32);
        let effect = DspEffectParams::External {
            plugin_id: "http://example.org/reverb".to_owned(),
            format: DspPluginFormat::Lv2,
            parameters: params,
            state_blob_b64: Some("SGVsbG8=".to_owned()),
        };
        let eff_json = serde_json::to_string(&effect).unwrap();
        assert!(eff_json.contains("\"external\""));
        assert!(eff_json.contains("\"lv2\""));
        assert_eq!(
            serde_json::from_str::<DspEffectParams>(&eff_json).unwrap(),
            effect
        );
    }
}
