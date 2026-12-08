//! Reference [`AudioEffect`] implementation: smoothed stereo trim gain.
//!
//! Serves both as a built-in utility effect and as the canonical template for implementing
//! new effects in `klang-effects`.

use klang_dsp::{
    AudioBuffer, AudioEffect, EffectCategory, EffectDescriptor, ParameterDescriptor, ParameterUnit,
    db_to_linear,
};

const PARAMETERS: &[ParameterDescriptor] = &[ParameterDescriptor {
    id: "gain_db",
    name: "Gain",
    min: -60.0,
    max: 18.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
}];

/// Static descriptor for [`GainEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "gain",
    name: "Gain",
    category: EffectCategory::Utility,
    parameters: PARAMETERS,
};

/// Real-time safe stereo trim gain with one-pole parameter smoothing to prevent zipper noise.
#[derive(Debug, Clone)]
pub struct GainEffect {
    gain_db: f32,
    target_linear: f32,
    current_linear: f32,
    smooth_coeff: f32,
}

impl Default for GainEffect {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl GainEffect {
    /// Creates a [`GainEffect`] initialized to `gain_db` (clamped to `[-60.0, 18.0] dB`,
    /// defaulting to `0.0 dB` if `gain_db` is non-finite).
    pub fn new(gain_db: f32) -> Self {
        let clamped = if gain_db.is_finite() {
            gain_db.clamp(-60.0, 18.0)
        } else {
            0.0
        };
        let linear = db_to_linear(clamped);
        Self {
            gain_db: clamped,
            target_linear: linear,
            current_linear: linear,
            smooth_coeff: 0.01,
        }
    }

    /// Updates the target gain in dB (smoothed sample-by-sample in [`Self::process`]).
    ///
    /// Non-finite values are ignored.
    pub fn set_gain_db(&mut self, gain_db: f32) {
        if gain_db.is_finite() {
            let clamped = gain_db.clamp(-60.0, 18.0);
            self.gain_db = clamped;
            self.target_linear = db_to_linear(clamped);
        }
    }
}

impl AudioEffect for GainEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        // ~5 ms one-pole smoothing time constant.
        let sr = sample_rate_hz.max(8_000.0);
        self.smooth_coeff = 1.0 - (-1.0 / (0.005 * sr)).exp();
    }

    fn reset(&mut self) {
        self.current_linear = self.target_linear;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        let coeff = self.smooth_coeff;
        let target = self.target_linear;
        let mut current = self.current_linear;

        for (left, right) in buffer.iter_frames_mut() {
            current += (target - current) * coeff;
            *left *= current;
            *right *= current;
        }
        self.current_linear = current;
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if id == "gain_db" && value.is_finite() {
            self.set_gain_db(value);
            true
        } else {
            false
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        (id == "gain_db").then_some(self.gain_db)
    }
}
