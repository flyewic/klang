//! Noise gate / downward expander implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    ParameterDescriptor, ParameterUnit, db_to_linear, linear_to_db, sanitize_param,
    sanitize_sample, sanitize_sample_rate,
};

const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        id: "threshold_db",
        name: "Threshold",
        min: -80.0,
        max: 0.0,
        default: -40.0,
        unit: ParameterUnit::Decibels,
    },
    ParameterDescriptor {
        id: "ratio",
        name: "Ratio",
        min: 1.0,
        max: 20.0,
        default: 6.0,
        unit: ParameterUnit::Ratio,
    },
    ParameterDescriptor {
        id: "attack_ms",
        name: "Attack",
        min: 0.1,
        max: 100.0,
        default: 2.0,
        unit: ParameterUnit::Milliseconds,
    },
    ParameterDescriptor {
        id: "hold_ms",
        name: "Hold",
        min: 0.0,
        max: 500.0,
        default: 40.0,
        unit: ParameterUnit::Milliseconds,
    },
    ParameterDescriptor {
        id: "release_ms",
        name: "Release",
        min: 5.0,
        max: 2_000.0,
        default: 120.0,
        unit: ParameterUnit::Milliseconds,
    },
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
    det_attack_coeff: f32,
    det_release_coeff: f32,
    hold_samples: usize,
    hold_remaining: usize,
    env_linear: f32,
    gain_db: f32,
}

impl Default for NoiseGateEffect {
    fn default() -> Self {
        Self::new(-40.0, 6.0, 2.0, 40.0, 120.0)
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
            threshold_db: sanitize_param(threshold_db, -40.0, -80.0, 0.0),
            ratio: sanitize_param(ratio, 6.0, 1.0, 20.0),
            attack_ms: sanitize_param(attack_ms, 2.0, 0.1, 100.0),
            hold_ms: sanitize_param(hold_ms, 40.0, 0.0, 500.0),
            release_ms: sanitize_param(release_ms, 120.0, 5.0, 2_000.0),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            det_attack_coeff: 0.0,
            det_release_coeff: 0.0,
            hold_samples: 0,
            hold_remaining: 0,
            env_linear: 0.0,
            gain_db: 0.0,
        };
        gate.update_coeffs();
        gate
    }

    fn update_coeffs(&mut self) {
        let sr = sanitize_sample_rate(self.sample_rate_hz);
        self.attack_coeff = (-1.0 / ((self.attack_ms * 0.001).max(1e-4) * sr)).exp();
        self.release_coeff = (-1.0 / ((self.release_ms * 0.001).max(1e-4) * sr)).exp();
        // Fast peak detector (~0.5 ms attack, 15 ms release) prevents zero-crossing chatter
        // even when hold_ms == 0.
        self.det_attack_coeff = (-1.0 / (0.0005 * sr)).exp();
        self.det_release_coeff = (-1.0 / (0.015 * sr)).exp();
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
        self.env_linear = 0.0;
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
        let det_att = self.det_attack_coeff;
        let det_rel = self.det_release_coeff;
        let hold_max = self.hold_samples;

        let mut env_lin = self.env_linear;
        let mut gain_db = self.gain_db;
        let mut hold_rem = self.hold_remaining;

        for (left, right) in buffer.iter_frames_mut() {
            let l = sanitize_sample(*left);
            let r = sanitize_sample(*right);
            let peak = l.abs().max(r.abs());
            let det_c = if peak > env_lin { det_att } else { det_rel };
            env_lin = det_c * env_lin + (1.0 - det_c) * peak;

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
            *left = l * lin;
            *right = r * lin;
        }

        self.env_linear = if env_lin < 1e-12 { 0.0 } else { env_lin };
        self.gain_db = gain_db;
        self.hold_remaining = hold_rem;
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "threshold_db" => self.threshold_db = value.clamp(-80.0, 0.0),
            "ratio" => self.ratio = value.clamp(1.0, 20.0),
            "attack_ms" => {
                self.attack_ms = value.clamp(0.1, 100.0);
                self.update_coeffs();
            }
            "hold_ms" => {
                self.hold_ms = value.clamp(0.0, 500.0);
                self.update_coeffs();
            }
            "release_ms" => {
                self.release_ms = value.clamp(5.0, 2_000.0);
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
