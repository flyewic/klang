//! Real-time safe DSP interface, audio buffer, parameter descriptors, and [`DspChain`] runner.
//!
//! Concrete built-in effects (Parametric EQ, Noise Suppression, Gate, Compressor, Limiter,
//! De-Esser) live in the separate `klang-effects` crate and implement [`AudioEffect`].

mod buffer;
mod chain;
mod descriptor;
mod effect;

/// Default audio sample rate in Hz used when no PipeWire rate is negotiated yet.
pub const DEFAULT_SAMPLE_RATE_HZ: u32 = 48_000;

/// Default maximum block size in frames used when constructing a default [`DspChain`].
pub const DEFAULT_MAX_BLOCK_SIZE: usize = 256;

pub use buffer::AudioBuffer;
pub use chain::{BypassState, ChainError, DspChain, EffectSlot};
pub use descriptor::{EffectCategory, EffectDescriptor, ParameterDescriptor, ParameterUnit};
pub use effect::AudioEffect;

/// Converts decibels to a linear amplitude gain factor (`10^(db / 20)`).
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Converts a linear amplitude value to decibels (`20 * log10(linear)`), floored at `-120.0 dB`.
pub fn linear_to_db(linear: f32) -> f32 {
    if linear <= 1e-6 {
        -120.0
    } else {
        20.0 * linear.log10()
    }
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
