//! Noise gate / downward expander implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    EnvelopeFollower, ParameterDescriptor, ParameterUnit, db_to_linear, exp_decay_coeff,
    linear_to_db, sanitize_sample, sanitize_sample_rate,
};

const PARAM_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -80.0,
    max: 0.0,
    default: -40.0,
    unit: ParameterUnit::Decibels,
};
const PARAM_RATIO: ParameterDescriptor = ParameterDescriptor {
    id: "ratio",
    name: "Ratio",
    min: 1.0,
    max: 20.0,
    default: 6.0,
    unit: ParameterUnit::Ratio,
};
const PARAM_ATTACK_MS: ParameterDescriptor = ParameterDescriptor {
    id: "attack_ms",
    name: "Attack",
    min: 0.1,
    max: 100.0,
    default: 2.0,
    unit: ParameterUnit::Milliseconds,
};
const PARAM_HOLD_MS: ParameterDescriptor = ParameterDescriptor {
    id: "hold_ms",
    name: "Hold",
    min: 0.0,
    max: 500.0,
    default: 40.0,
    unit: ParameterUnit::Milliseconds,
};
const PARAM_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 5.0,
    max: 2_000.0,
    default: 120.0,
    unit: ParameterUnit::Milliseconds,
};

const PARAMETERS: &[ParameterDescriptor] = &[
    PARAM_THRESHOLD_DB,
    PARAM_RATIO,
    PARAM_ATTACK_MS,
    PARAM_HOLD_MS,
    PARAM_RELEASE_MS,
];

/// Static descriptor for [`NoiseGateEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "noise_gate",
    name: "Noise Gate",
    category: EffectCategory::Dynamics,
    parameters: PARAMETERS,
};

/// Real-time safe stereo noise gate / downward expander with peak-envelope detector and hold timer.
#[derive(Debug, Clone)]
pub struct NoiseGateEffect {
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    hold_ms: f32,
    release_ms: f32,
    sample_rate_hz: f32,
    attack_coeff: f32,
    release_coeff: f32,
    detector: EnvelopeFollower,
    hold_samples: usize,
    hold_remaining: usize,
    gain_db: f32,
}

impl Default for NoiseGateEffect {
    fn default() -> Self {
        Self::new(
            PARAM_THRESHOLD_DB.default,
            PARAM_RATIO.default,
            PARAM_ATTACK_MS.default,
            PARAM_HOLD_MS.default,
            PARAM_RELEASE_MS.default,
        )
    }
}

impl NoiseGateEffect {
    /// Creates a [`NoiseGateEffect`] with the given dynamics parameters.
    pub fn new(
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        hold_ms: f32,
        release_ms: f32,
    ) -> Self {
        let mut gate = Self {
            threshold_db: PARAM_THRESHOLD_DB.sanitize(threshold_db),
            ratio: PARAM_RATIO.sanitize(ratio),
            attack_ms: PARAM_ATTACK_MS.sanitize(attack_ms),
            hold_ms: PARAM_HOLD_MS.sanitize(hold_ms),
            release_ms: PARAM_RELEASE_MS.sanitize(release_ms),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            detector: EnvelopeFollower::default(),
            hold_samples: 0,
            hold_remaining: 0,
            gain_db: 0.0,
        };
        gate.update_coeffs();
        gate
    }

    fn update_coeffs(&mut self) {
        let sr = sanitize_sample_rate(self.sample_rate_hz);
        self.attack_coeff = exp_decay_coeff(self.attack_ms, sr);
        self.release_coeff = exp_decay_coeff(self.release_ms, sr);
        // Fast peak detector (~0.5 ms attack, 15 ms release) prevents zero-crossing chatter
        // even when hold_ms == 0.
        self.detector.set_times(0.5, 15.0, sr);
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "hold_ms is bounded in [0, 500] and sr is bounded in [8_000, 384_000]"
        )]
        let hold = ((self.hold_ms * 0.001) * sr).round() as usize;
        self.hold_samples = hold;
        self.hold_remaining = self.hold_remaining.min(self.hold_samples);
    }
}

impl AudioEffect for NoiseGateEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_coeffs();
    }

    fn reset(&mut self) {
        self.hold_remaining = 0;
        self.detector.reset();
        self.gain_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let thresh = self.threshold_db;
        let slope = 1.0 - self.ratio;
        let att = self.attack_coeff;
        let rel = self.release_coeff;
        let hold_max = self.hold_samples;

        let mut detector = self.detector;
        let mut gain_db = self.gain_db;
        let mut hold_rem = self.hold_remaining;

        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        for frame_idx in 0..frames {
            let mut peak = 0.0_f32;
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    let s = sanitize_sample(*sample);
                    *sample = s;
                    peak = peak.max(s.abs());
                }
            }
            let env_lin = detector.process_sample(peak);

            let level_db = linear_to_db(env_lin);
            let target_db = if level_db >= thresh {
                hold_rem = hold_max;
                0.0
            } else if hold_rem > 0 {
                hold_rem -= 1;
                0.0
            } else {
                ((thresh - level_db) * slope).clamp(-80.0, 0.0)
            };

            let coeff = if target_db > gain_db { att } else { rel };
            gain_db = coeff * gain_db + (1.0 - coeff) * target_db;
            let lin = if gain_db < -1e-4 {
                db_to_linear(gain_db)
            } else {
                1.0
            };
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample *= lin;
                }
            }
        }

        detector.flush_denormals();
        self.detector = detector;
        self.gain_db = gain_db;
        self.hold_remaining = hold_rem;
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "threshold_db" => self.threshold_db = PARAM_THRESHOLD_DB.clamp(value),
            "ratio" => self.ratio = PARAM_RATIO.clamp(value),
            "attack_ms" => {
                self.attack_ms = PARAM_ATTACK_MS.clamp(value);
                self.update_coeffs();
            }
            "hold_ms" => {
                self.hold_ms = PARAM_HOLD_MS.clamp(value);
                self.update_coeffs();
            }
            "release_ms" => {
                self.release_ms = PARAM_RELEASE_MS.clamp(value);
                self.update_coeffs();
            }
            _ => return false,
        }
        true
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "threshold_db" => Some(self.threshold_db),
            "ratio" => Some(self.ratio),
            "attack_ms" => Some(self.attack_ms),
            "hold_ms" => Some(self.hold_ms),
            "release_ms" => Some(self.release_ms),
            _ => None,
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.gain_db.min(0.0)
    }
}
