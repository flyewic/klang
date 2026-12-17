//! Single source of truth for built-in effect descriptors and parameter metadata.
//!
//! CLI, GUI, engine, and effect implementations all consume these static descriptors so
//! parameter IDs, names, ranges, defaults, and units cannot drift between layers.

use crate::descriptor::{EffectCategory, EffectDescriptor, ParameterDescriptor, ParameterUnit};

/// Preamp gain parameter for the built-in parametric EQ.
pub const PARAMETRIC_EQ_PREAMP_DB: ParameterDescriptor = ParameterDescriptor {
    id: "preamp_db",
    name: "Preamp",
    min: -24.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in parametric EQ effect.
pub const PARAMETRIC_EQ_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "parametric_eq",
    name: "Parametric EQ",
    category: EffectCategory::Eq,
    parameters: &[PARAMETRIC_EQ_PREAMP_DB],
};

/// Voice activity threshold parameter for noise suppression.
pub const NOISE_SUPPRESSION_VAD_THRESHOLD: ParameterDescriptor = ParameterDescriptor {
    id: "vad_threshold",
    name: "VAD Threshold",
    min: 0.0,
    max: 1.0,
    default: 0.5,
    unit: ParameterUnit::Percent,
};

/// Wet/dry mix parameter for noise suppression.
pub const NOISE_SUPPRESSION_MIX: ParameterDescriptor = ParameterDescriptor {
    id: "mix",
    name: "Wet/Dry Mix",
    min: 0.0,
    max: 1.0,
    default: 1.0,
    unit: ParameterUnit::Percent,
};

/// Static descriptor for the built-in noise suppression effect.
pub const NOISE_SUPPRESSION_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "noise_suppression",
    name: "Noise Suppression",
    category: EffectCategory::Restoration,
    parameters: &[NOISE_SUPPRESSION_VAD_THRESHOLD, NOISE_SUPPRESSION_MIX],
};

/// Threshold parameter for the noise gate.
pub const NOISE_GATE_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -80.0,
    max: 0.0,
    default: -40.0,
    unit: ParameterUnit::Decibels,
};

/// Expansion ratio parameter for the noise gate.
pub const NOISE_GATE_RATIO: ParameterDescriptor = ParameterDescriptor {
    id: "ratio",
    name: "Ratio",
    min: 1.0,
    max: 20.0,
    default: 6.0,
    unit: ParameterUnit::Ratio,
};

/// Attack time parameter for the noise gate.
pub const NOISE_GATE_ATTACK_MS: ParameterDescriptor = ParameterDescriptor {
    id: "attack_ms",
    name: "Attack",
    min: 0.1,
    max: 100.0,
    default: 2.0,
    unit: ParameterUnit::Milliseconds,
};

/// Hold time parameter for the noise gate.
pub const NOISE_GATE_HOLD_MS: ParameterDescriptor = ParameterDescriptor {
    id: "hold_ms",
    name: "Hold",
    min: 0.0,
    max: 500.0,
    default: 40.0,
    unit: ParameterUnit::Milliseconds,
};

/// Release time parameter for the noise gate.
pub const NOISE_GATE_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 5.0,
    max: 2_000.0,
    default: 120.0,
    unit: ParameterUnit::Milliseconds,
};

/// Static descriptor for the built-in noise gate effect.
pub const NOISE_GATE_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "noise_gate",
    name: "Noise Gate",
    category: EffectCategory::Dynamics,
    parameters: &[
        NOISE_GATE_THRESHOLD_DB,
        NOISE_GATE_RATIO,
        NOISE_GATE_ATTACK_MS,
        NOISE_GATE_HOLD_MS,
        NOISE_GATE_RELEASE_MS,
    ],
};

/// Threshold parameter for the compressor.
pub const COMPRESSOR_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -60.0,
    max: 0.0,
    default: -18.0,
    unit: ParameterUnit::Decibels,
};

/// Ratio parameter for the compressor.
pub const COMPRESSOR_RATIO: ParameterDescriptor = ParameterDescriptor {
    id: "ratio",
    name: "Ratio",
    min: 1.0,
    max: 20.0,
    default: 4.0,
    unit: ParameterUnit::Ratio,
};

/// Soft-knee width parameter for the compressor.
pub const COMPRESSOR_KNEE_DB: ParameterDescriptor = ParameterDescriptor {
    id: "knee_db",
    name: "Knee",
    min: 0.0,
    max: 24.0,
    default: 6.0,
    unit: ParameterUnit::Decibels,
};

/// Attack time parameter for the compressor.
pub const COMPRESSOR_ATTACK_MS: ParameterDescriptor = ParameterDescriptor {
    id: "attack_ms",
    name: "Attack",
    min: 0.1,
    max: 200.0,
    default: 10.0,
    unit: ParameterUnit::Milliseconds,
};

/// Release time parameter for the compressor.
pub const COMPRESSOR_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 5.0,
    max: 2_000.0,
    default: 100.0,
    unit: ParameterUnit::Milliseconds,
};

/// Makeup gain parameter for the compressor.
pub const COMPRESSOR_MAKEUP_DB: ParameterDescriptor = ParameterDescriptor {
    id: "makeup_db",
    name: "Makeup Gain",
    min: -12.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in compressor effect.
pub const COMPRESSOR_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "compressor",
    name: "Compressor",
    category: EffectCategory::Dynamics,
    parameters: &[
        COMPRESSOR_THRESHOLD_DB,
        COMPRESSOR_RATIO,
        COMPRESSOR_KNEE_DB,
        COMPRESSOR_ATTACK_MS,
        COMPRESSOR_RELEASE_MS,
        COMPRESSOR_MAKEUP_DB,
    ],
};

/// Output ceiling parameter for the limiter.
pub const LIMITER_CEILING_DB: ParameterDescriptor = ParameterDescriptor {
    id: "ceiling_db",
    name: "Ceiling",
    min: -24.0,
    max: 0.0,
    default: -1.0,
    unit: ParameterUnit::Decibels,
};

/// Release time parameter for the limiter.
pub const LIMITER_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 1.0,
    max: 500.0,
    default: 50.0,
    unit: ParameterUnit::Milliseconds,
};

/// Static descriptor for the built-in limiter effect.
pub const LIMITER_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "limiter",
    name: "Limiter",
    category: EffectCategory::Dynamics,
    parameters: &[LIMITER_CEILING_DB, LIMITER_RELEASE_MS],
};

/// Center frequency parameter for the de-esser.
pub const DE_ESSER_FREQ_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "freq_hz",
    name: "Frequency",
    min: 2_000.0,
    max: 12_000.0,
    default: 6_500.0,
    unit: ParameterUnit::Hertz,
};

/// Threshold parameter for the de-esser.
pub const DE_ESSER_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -60.0,
    max: 0.0,
    default: -24.0,
    unit: ParameterUnit::Decibels,
};

/// Ratio parameter for the de-esser.
pub const DE_ESSER_RATIO: ParameterDescriptor = ParameterDescriptor {
    id: "ratio",
    name: "Ratio",
    min: 1.0,
    max: 12.0,
    default: 4.0,
    unit: ParameterUnit::Ratio,
};

/// Maximum high-band reduction parameter for the de-esser.
pub const DE_ESSER_MAX_REDUCTION_DB: ParameterDescriptor = ParameterDescriptor {
    id: "max_reduction_db",
    name: "Max Reduction",
    min: 0.0,
    max: 24.0,
    default: 10.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in de-esser effect.
pub const DE_ESSER_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "de_esser",
    name: "De-Esser",
    category: EffectCategory::Dynamics,
    parameters: &[
        DE_ESSER_FREQ_HZ,
        DE_ESSER_THRESHOLD_DB,
        DE_ESSER_RATIO,
        DE_ESSER_MAX_REDUCTION_DB,
    ],
};

/// Threshold parameter for the sidechain ducker.
pub const SIDECHAIN_DUCKER_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -60.0,
    max: 0.0,
    default: -24.0,
    unit: ParameterUnit::Decibels,
};

/// Reduction parameter for the sidechain ducker.
pub const SIDECHAIN_DUCKER_REDUCTION_DB: ParameterDescriptor = ParameterDescriptor {
    id: "reduction_db",
    name: "Reduction",
    min: -48.0,
    max: 0.0,
    default: -12.0,
    unit: ParameterUnit::Decibels,
};

/// Attack time parameter for the sidechain ducker.
pub const SIDECHAIN_DUCKER_ATTACK_MS: ParameterDescriptor = ParameterDescriptor {
    id: "attack_ms",
    name: "Attack",
    min: 1.0,
    max: 200.0,
    default: 10.0,
    unit: ParameterUnit::Milliseconds,
};

/// Release time parameter for the sidechain ducker.
pub const SIDECHAIN_DUCKER_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 20.0,
    max: 2_000.0,
    default: 250.0,
    unit: ParameterUnit::Milliseconds,
};

/// Static descriptor for the built-in sidechain ducker effect.
pub const SIDECHAIN_DUCKER_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "sidechain_ducker",
    name: "Sidechain Ducker",
    category: EffectCategory::Dynamics,
    parameters: &[
        SIDECHAIN_DUCKER_THRESHOLD_DB,
        SIDECHAIN_DUCKER_REDUCTION_DB,
        SIDECHAIN_DUCKER_ATTACK_MS,
        SIDECHAIN_DUCKER_RELEASE_MS,
    ],
};

/// Target loudness parameter for the loudness auto-gain effect.
pub const LOUDNESS_TARGET_LUFS: ParameterDescriptor = ParameterDescriptor {
    id: "target_lufs",
    name: "Target Loudness",
    min: -36.0,
    max: -6.0,
    default: -16.0,
    unit: ParameterUnit::Decibels,
};

/// Maximum boost parameter for the loudness auto-gain effect.
pub const LOUDNESS_MAX_BOOST_DB: ParameterDescriptor = ParameterDescriptor {
    id: "max_boost_db",
    name: "Max Boost",
    min: 0.0,
    max: 18.0,
    default: 9.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in loudness auto-gain effect.
pub const LOUDNESS_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "loudness",
    name: "Loudness Auto-Gain",
    category: EffectCategory::Dynamics,
    parameters: &[LOUDNESS_TARGET_LUFS, LOUDNESS_MAX_BOOST_DB],
};

/// Low crossover parameter for the multiband compressor.
pub const MULTIBAND_COMPRESSOR_LOW_CROSSOVER_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "low_crossover_hz",
    name: "Low Crossover",
    min: 60.0,
    max: 1_000.0,
    default: 250.0,
    unit: ParameterUnit::Hertz,
};

/// High crossover parameter for the multiband compressor.
pub const MULTIBAND_COMPRESSOR_HIGH_CROSSOVER_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "high_crossover_hz",
    name: "High Crossover",
    min: 1_000.0,
    max: 12_000.0,
    default: 3_000.0,
    unit: ParameterUnit::Hertz,
};

/// Threshold parameter for the multiband compressor.
pub const MULTIBAND_COMPRESSOR_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -60.0,
    max: 0.0,
    default: -18.0,
    unit: ParameterUnit::Decibels,
};

/// Ratio parameter for the multiband compressor.
pub const MULTIBAND_COMPRESSOR_RATIO: ParameterDescriptor = ParameterDescriptor {
    id: "ratio",
    name: "Ratio",
    min: 1.0,
    max: 20.0,
    default: 3.0,
    unit: ParameterUnit::Ratio,
};

/// Makeup gain parameter for the multiband compressor.
pub const MULTIBAND_COMPRESSOR_MAKEUP_DB: ParameterDescriptor = ParameterDescriptor {
    id: "makeup_db",
    name: "Makeup Gain",
    min: -12.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in multiband compressor effect.
pub const MULTIBAND_COMPRESSOR_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "multiband_compressor",
    name: "Multiband Compressor",
    category: EffectCategory::Dynamics,
    parameters: &[
        MULTIBAND_COMPRESSOR_LOW_CROSSOVER_HZ,
        MULTIBAND_COMPRESSOR_HIGH_CROSSOVER_HZ,
        MULTIBAND_COMPRESSOR_THRESHOLD_DB,
        MULTIBAND_COMPRESSOR_RATIO,
        MULTIBAND_COMPRESSOR_MAKEUP_DB,
    ],
};

/// Impulse-response gain parameter for the convolver.
pub const CONVOLVER_GAIN_DB: ParameterDescriptor = ParameterDescriptor {
    id: "gain_db",
    name: "IR Gain",
    min: -24.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// Wet/dry mix parameter for the convolver.
pub const CONVOLVER_MIX: ParameterDescriptor = ParameterDescriptor {
    id: "mix",
    name: "Wet/Dry Mix",
    min: 0.0,
    max: 1.0,
    default: 1.0,
    unit: ParameterUnit::Ratio,
};

/// Static descriptor for the built-in convolver effect.
pub const CONVOLVER_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "convolver",
    name: "Convolver",
    category: EffectCategory::Utility,
    parameters: &[CONVOLVER_GAIN_DB, CONVOLVER_MIX],
};

/// Crossover frequency parameter for the 2-way crossover.
pub const CROSSOVER_CROSSOVER_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "crossover_hz",
    name: "Crossover Frequency",
    min: 40.0,
    max: 16_000.0,
    default: 120.0,
    unit: ParameterUnit::Hertz,
};

/// Low-band gain parameter for the 2-way crossover.
pub const CROSSOVER_LOW_GAIN_DB: ParameterDescriptor = ParameterDescriptor {
    id: "low_gain_db",
    name: "Low Band Gain",
    min: -24.0,
    max: 12.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// High-band gain parameter for the 2-way crossover.
pub const CROSSOVER_HIGH_GAIN_DB: ParameterDescriptor = ParameterDescriptor {
    id: "high_gain_db",
    name: "High Band Gain",
    min: -24.0,
    max: 12.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// High-band polarity invert parameter for the 2-way crossover.
pub const CROSSOVER_INVERT_HIGH: ParameterDescriptor = ParameterDescriptor {
    id: "invert_high",
    name: "Invert High Band",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

/// Static descriptor for the built-in 2-way crossover effect.
pub const CROSSOVER_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "crossover",
    name: "2-Way Crossover",
    category: EffectCategory::Utility,
    parameters: &[
        CROSSOVER_CROSSOVER_HZ,
        CROSSOVER_LOW_GAIN_DB,
        CROSSOVER_HIGH_GAIN_DB,
        CROSSOVER_INVERT_HIGH,
    ],
};

/// Cutoff frequency parameter for the BS2B crossfeed effect.
pub const CROSSFEED_FCUT_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "fcut_hz",
    name: "Cutoff Frequency",
    min: 300.0,
    max: 2_000.0,
    default: 700.0,
    unit: ParameterUnit::Hertz,
};

/// Feed level parameter for the BS2B crossfeed effect.
pub const CROSSFEED_FEED_DB: ParameterDescriptor = ParameterDescriptor {
    id: "feed_db",
    name: "Feed Level",
    min: 1.0,
    max: 15.0,
    default: 4.5,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in BS2B crossfeed effect.
pub const CROSSFEED_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "crossfeed",
    name: "BS2B Crossfeed",
    category: EffectCategory::Utility,
    parameters: &[CROSSFEED_FCUT_HZ, CROSSFEED_FEED_DB],
};

/// Stereo width parameter for the stereo tools effect.
pub const STEREO_TOOLS_WIDTH: ParameterDescriptor = ParameterDescriptor {
    id: "width",
    name: "Stereo Width",
    min: 0.0,
    max: 2.0,
    default: 1.0,
    unit: ParameterUnit::Ratio,
};

/// Channel swap parameter for the stereo tools effect.
pub const STEREO_TOOLS_SWAP_CHANNELS: ParameterDescriptor = ParameterDescriptor {
    id: "swap_channels",
    name: "Swap L/R",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

/// Left polarity invert parameter for the stereo tools effect.
pub const STEREO_TOOLS_INVERT_LEFT: ParameterDescriptor = ParameterDescriptor {
    id: "invert_left",
    name: "Invert Left",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

/// Right polarity invert parameter for the stereo tools effect.
pub const STEREO_TOOLS_INVERT_RIGHT: ParameterDescriptor = ParameterDescriptor {
    id: "invert_right",
    name: "Invert Right",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

/// Static descriptor for the built-in stereo tools effect.
pub const STEREO_TOOLS_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "stereo_tools",
    name: "Stereo Tools",
    category: EffectCategory::Utility,
    parameters: &[
        STEREO_TOOLS_WIDTH,
        STEREO_TOOLS_SWAP_CHANNELS,
        STEREO_TOOLS_INVERT_LEFT,
        STEREO_TOOLS_INVERT_RIGHT,
    ],
};

/// Frequency parameter for the signal generator.
pub const SIGNAL_GENERATOR_FREQ_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "freq_hz",
    name: "Frequency",
    min: 20.0,
    max: 20_000.0,
    default: 1_000.0,
    unit: ParameterUnit::Hertz,
};

/// Level parameter for the signal generator.
pub const SIGNAL_GENERATOR_LEVEL_DB: ParameterDescriptor = ParameterDescriptor {
    id: "level_db",
    name: "Level",
    min: -60.0,
    max: -3.0,
    default: -18.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in signal generator effect.
pub const SIGNAL_GENERATOR_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "signal_generator",
    name: "Signal Generator",
    category: EffectCategory::Utility,
    parameters: &[SIGNAL_GENERATOR_FREQ_HZ, SIGNAL_GENERATOR_LEVEL_DB],
};

/// Gain parameter for the built-in trim gain effect.
pub const GAIN_GAIN_DB: ParameterDescriptor = ParameterDescriptor {
    id: "gain_db",
    name: "Gain",
    min: -60.0,
    max: 18.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

/// Static descriptor for the built-in trim gain effect.
pub const GAIN_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "gain",
    name: "Gain",
    category: EffectCategory::Utility,
    parameters: &[GAIN_GAIN_DB],
};

/// All built-in effect descriptors in stable presentation order.
static BUILTIN_EFFECTS: [EffectDescriptor; 15] = [
    PARAMETRIC_EQ_DESCRIPTOR,
    NOISE_SUPPRESSION_DESCRIPTOR,
    NOISE_GATE_DESCRIPTOR,
    COMPRESSOR_DESCRIPTOR,
    LIMITER_DESCRIPTOR,
    DE_ESSER_DESCRIPTOR,
    SIDECHAIN_DUCKER_DESCRIPTOR,
    LOUDNESS_DESCRIPTOR,
    MULTIBAND_COMPRESSOR_DESCRIPTOR,
    CONVOLVER_DESCRIPTOR,
    CROSSOVER_DESCRIPTOR,
    CROSSFEED_DESCRIPTOR,
    STEREO_TOOLS_DESCRIPTOR,
    SIGNAL_GENERATOR_DESCRIPTOR,
    GAIN_DESCRIPTOR,
];

/// Returns all built-in effect descriptors in stable presentation order.
pub fn effects() -> &'static [EffectDescriptor] {
    &BUILTIN_EFFECTS
}

/// Looks up a built-in effect descriptor by its stable effect ID.
pub fn effect(id: &str) -> Option<&'static EffectDescriptor> {
    BUILTIN_EFFECTS
        .iter()
        .find(|descriptor| descriptor.id == id)
}

/// Looks up a parameter descriptor by effect ID and parameter ID.
pub fn parameter(effect_id: &str, param_id: &str) -> Option<&'static ParameterDescriptor> {
    effect(effect_id)?
        .parameters
        .iter()
        .find(|descriptor| descriptor.id == param_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_builtin_effects_and_parameter_lookups() {
        assert_eq!(effects().len(), 15);
        for descriptor in effects() {
            let by_id = effect(descriptor.id).expect("descriptor must be discoverable");
            assert_eq!(by_id.id, descriptor.id);
            for param in descriptor.parameters {
                let found =
                    parameter(descriptor.id, param.id).expect("parameter must be discoverable");
                assert_eq!(found.id, param.id);
                assert!(found.min <= found.default && found.default <= found.max);
            }
        }
        assert!(effect("__nonexistent__").is_none());
        assert!(parameter("compressor", "__nonexistent__").is_none());
        assert!(parameter("__nonexistent__", "threshold_db").is_none());
    }
}
