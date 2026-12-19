//! Real-time safe DSP interface, audio buffer, parameter descriptors, and [`DspChain`] runner.
//!
//! Concrete built-in effects (Parametric EQ, Noise Suppression, Gate, Compressor, Limiter,
//! De-Esser) live in the separate `klang-effects` crate and implement [`AudioEffect`].

mod biquad;
mod buffer;
pub mod builtin;
mod chain;
mod descriptor;
mod effect;
mod external;
mod meter;
mod processor;
mod sidechain;
mod smoother;
mod spectrum;

/// Default audio sample rate in Hz used when no PipeWire rate is negotiated yet.
pub const DEFAULT_SAMPLE_RATE_HZ: u32 = 48_000;

/// Default audio sample rate in Hz as `f32` (exact representation of `48_000`).
pub const DEFAULT_SAMPLE_RATE_F32: f32 = 48_000.0;

/// Default maximum block size in frames used when constructing a default [`DspChain`].
pub const DEFAULT_MAX_BLOCK_SIZE: usize = 256;

pub use biquad::{BiquadCoeffs, BiquadFilter, BiquadKind};
pub use buffer::{AudioBuffer, MAX_AUDIO_CHANNELS};
pub use chain::{BypassState, ChainError, DspChain, EffectSlot};
pub use descriptor::{EffectCategory, EffectDescriptor, ParameterDescriptor, ParameterUnit};
pub use effect::AudioEffect;
pub use external::{
    ExternalAudioProcessor, ExternalParamDescriptor, ExternalPluginBridge,
    ExternalPluginDescriptor, ExternalPluginError, ExternalPluginFormat, ExternalPluginHost,
    ExternalPluginState, PassthroughExternalProcessor, PassthroughPluginHost, default_clap_paths,
    default_lv2_paths, discover_clap_plugins, discover_external_dsp_plugins, discover_lv2_plugins,
};
pub use meter::{
    AtomicMeterSnapshot, LinearMeterReading, METER_FLOOR_DB, MeterReading, StereoMeter,
};
pub use processor::{
    DspCommand, DspNodeController, DspNodeProcessor, InitialNodeGain, ParamKey, dsp_node_channel,
};
pub use sidechain::SidechainEnvelopeBus;
pub use smoother::{EnvelopeFollower, OnePoleSmoother, exp_decay_coeff};
pub use spectrum::{
    AudioTapConsumer, AudioTapProducer, DEFAULT_FFT_SIZE, DEFAULT_SPECTRUM_BINS,
    DEFAULT_TAP_CAPACITY, SpectrumAnalyzer, audio_tap,
};

/// Converts decibels to a linear amplitude gain factor (`10^(db / 20)`).
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Converts a linear amplitude value to decibels (`20 * log10(linear)`), floored at `-120.0 dB`.
pub fn linear_to_db(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 1e-6 {
        -120.0
    } else {
        20.0 * linear.log10()
    }
}

/// Sanitizes an audio sample rate into the finite range `8_000.0..=384_000.0` Hz
/// (defaulting to `48_000.0` Hz when non-finite).
pub fn sanitize_sample_rate(sample_rate_hz: f32) -> f32 {
    if sample_rate_hz.is_finite() {
        sample_rate_hz.clamp(8_000.0, 384_000.0)
    } else {
        DEFAULT_SAMPLE_RATE_F32
    }
}

/// Clamps a finite parameter `val` to `[min, max]`, falling back to `default` if non-finite.
#[inline]
pub fn sanitize_param(val: f32, default: f32, min: f32, max: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        default
    }
}

/// Replaces non-finite audio samples (`NaN`, `±Inf`) with `0.0` so stateful processors never latch.
#[inline]
pub fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_linear_conversions_roundtrip() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-6);
        assert!((linear_to_db(db_to_linear(-6.0)) - (-6.0)).abs() < 1e-4);
        assert_eq!(linear_to_db(0.0), -120.0);
    }
}
