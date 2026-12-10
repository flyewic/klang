//! Reference [`AudioEffect`] implementation: smoothed stereo trim gain.
//!
//! Serves both as a built-in utility effect and as the canonical template for implementing
//! new effects in `klang-effects`.

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    OnePoleSmoother, ParameterDescriptor, ParameterUnit, db_to_linear, sanitize_sample,
};

const PARAM_GAIN_DB: ParameterDescriptor = ParameterDescriptor {
    id: "gain_db",
    name: "Gain",
    min: -60.0,
    max: 18.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

const PARAMETERS: &[ParameterDescriptor] = &[PARAM_GAIN_DB];

/// Static descriptor for [`GainEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "gain",
    name: "Gain",
    category: EffectCategory::Utility,
    parameters: PARAMETERS,
};

/// Real-time safe stereo trim gain using [`OnePoleSmoother`] to prevent zipper noise.
#[derive(Debug, Clone)]
pub struct GainEffect {
    gain_db: f32,
    smoother: OnePoleSmoother,
}

impl Default for GainEffect {
    fn default() -> Self {
        Self::new(PARAM_GAIN_DB.default)
    }
}

impl GainEffect {
    /// Creates a [`GainEffect`] initialized to `gain_db` (clamped to `[-60.0, 18.0] dB`,
    /// defaulting to `0.0 dB` if `gain_db` is non-finite).
    pub fn new(gain_db: f32) -> Self {
        let clamped = PARAM_GAIN_DB.sanitize(gain_db);
        let mut smoother = OnePoleSmoother::new(db_to_linear(clamped), 5.0);
        smoother.prepare(DEFAULT_SAMPLE_RATE_F32);
        Self {
            gain_db: clamped,
            smoother,
        }
    }

    /// Updates the target gain in dB (smoothed sample-by-sample in [`Self::process`]).
    pub fn set_gain_db(&mut self, gain_db: f32) {
        if gain_db.is_finite() {
            let clamped = PARAM_GAIN_DB.clamp(gain_db);
            self.gain_db = clamped;
            self.smoother.set_target(db_to_linear(clamped));
        }
    }
}

impl AudioEffect for GainEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.smoother.prepare(sample_rate_hz);
    }

    fn reset(&mut self) {
        self.smoother.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        for frame_idx in 0..frames {
            let g = self.smoother.next_sample();
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = sanitize_sample(*sample) * g;
                }
            }
        }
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
