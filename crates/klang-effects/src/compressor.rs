//! Soft-knee dynamic range compressor implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    OnePoleSmoother, ParameterDescriptor, ParameterUnit, db_to_linear, linear_to_db,
    sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        id: "threshold_db",
        name: "Threshold",
        min: -60.0,
        max: 0.0,
        default: -18.0,
        unit: ParameterUnit::Decibels,
    },
    ParameterDescriptor {
        id: "ratio",
        name: "Ratio",
        min: 1.0,
        max: 20.0,
        default: 4.0,
        unit: ParameterUnit::Ratio,
    },
    ParameterDescriptor {
        id: "knee_db",
        name: "Knee",
        min: 0.0,
        max: 24.0,
        default: 6.0,
        unit: ParameterUnit::Decibels,
    },
    ParameterDescriptor {
        id: "attack_ms",
        name: "Attack",
        min: 0.1,
        max: 200.0,
        default: 10.0,
        unit: ParameterUnit::Milliseconds,
    },
    ParameterDescriptor {
        id: "release_ms",
        name: "Release",
        min: 5.0,
        max: 2_000.0,
        default: 100.0,
        unit: ParameterUnit::Milliseconds,
    },
    ParameterDescriptor {
        id: "makeup_db",
        name: "Makeup Gain",
        min: -12.0,
        max: 24.0,
        default: 0.0,
        unit: ParameterUnit::Decibels,
    },
];

/// Static descriptor for [`CompressorEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "compressor",
    name: "Compressor",
    category: EffectCategory::Dynamics,
    parameters: PARAMETERS,
};

/// Real-time safe stereo feed-forward soft-knee compressor with linear peak envelope detection
/// and smoothed makeup gain.
#[derive(Debug, Clone)]
pub struct CompressorEffect {
    threshold_db: f32,
    ratio: f32,
    inv_ratio: f32,
    knee_db: f32,
    attack_ms: f32,
    release_ms: f32,
    makeup_db: f32,
    makeup_smoother: OnePoleSmoother,
    sample_rate_hz: f32,
    attack_coeff: f32,
    release_coeff: f32,
    env_linear: f32,
    last_gr_db: f32,
}

impl Default for CompressorEffect {
    fn default() -> Self {
        Self::new(-18.0, 4.0, 6.0, 10.0, 100.0, 0.0)
    }
}

impl CompressorEffect {
    /// Creates a [`CompressorEffect`] with the given dynamics parameters.
    pub fn new(
        threshold_db: f32,
        ratio: f32,
        knee_db: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_db: f32,
    ) -> Self {
        let makeup = sanitize_param(makeup_db, 0.0, -12.0, 24.0);
        let ratio = sanitize_param(ratio, 4.0, 1.0, 20.0);
        let mut comp = Self {
            threshold_db: sanitize_param(threshold_db, -18.0, -60.0, 0.0),
            ratio,
            inv_ratio: 1.0 / ratio,
            knee_db: sanitize_param(knee_db, 6.0, 0.0, 24.0),
            attack_ms: sanitize_param(attack_ms, 10.0, 0.1, 200.0),
            release_ms: sanitize_param(release_ms, 100.0, 5.0, 2_000.0),
            makeup_db: makeup,
            makeup_smoother: OnePoleSmoother::new(db_to_linear(makeup), 5.0),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            env_linear: 0.0,
            last_gr_db: 0.0,
        };
        comp.makeup_smoother.prepare(DEFAULT_SAMPLE_RATE_F32);
        comp.update_coeffs();
        comp
    }

    fn update_coeffs(&mut self) {
        let sr = sanitize_sample_rate(self.sample_rate_hz);
        self.attack_coeff = (-1.0 / ((self.attack_ms * 0.001).max(1e-4) * sr)).exp();
        self.release_coeff = (-1.0 / ((self.release_ms * 0.001).max(1e-4) * sr)).exp();
    }

    #[inline]
    fn compute_gain_reduction_db(&self, input_db: f32) -> f32 {
        let over = input_db - self.threshold_db;
        let half_knee = self.knee_db * 0.5;
        if self.knee_db <= 0.001 || over >= half_knee {
            if over <= 0.0 {
                0.0
            } else {
                over * (self.inv_ratio - 1.0)
            }
        } else if over <= -half_knee {
            0.0
        } else {
            let x = over + half_knee;
            (self.inv_ratio - 1.0) * x * x / (2.0 * self.knee_db)
        }
    }
}

impl AudioEffect for CompressorEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.makeup_smoother.prepare(self.sample_rate_hz);
        self.update_coeffs();
    }

    fn reset(&mut self) {
        self.env_linear = 0.0;
        self.last_gr_db = 0.0;
        self.makeup_smoother.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let att = self.attack_coeff;
        let rel = self.release_coeff;
        let mut env_lin = self.env_linear;
        let mut min_gr_db = 0.0_f32;

        for (left, right) in buffer.iter_frames_mut() {
            let l = sanitize_sample(*left);
            let r = sanitize_sample(*right);
            // Smooth the linear peak envelope before converting to dB so waveform zero-crossings
            // do not cause 2x-frequency gain ripple.
            let peak = l.abs().max(r.abs());
            let coeff = if peak > env_lin { att } else { rel };
            env_lin = coeff * env_lin + (1.0 - coeff) * peak;

            let gr_db = if env_lin > 1e-6 {
                self.compute_gain_reduction_db(linear_to_db(env_lin))
            } else {
                0.0
            };
            if gr_db < min_gr_db {
                min_gr_db = gr_db;
            }
            let gain = if gr_db < -1e-4 {
                db_to_linear(gr_db)
            } else {
                1.0
            } * self.makeup_smoother.next_sample();
            *left = l * gain;
            *right = r * gain;
        }

        self.env_linear = if env_lin < 1e-12 { 0.0 } else { env_lin };
        self.last_gr_db = min_gr_db.min(0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "threshold_db" => self.threshold_db = value.clamp(-60.0, 0.0),
            "ratio" => {
                self.ratio = value.clamp(1.0, 20.0);
                self.inv_ratio = 1.0 / self.ratio;
            }
            "knee_db" => self.knee_db = value.clamp(0.0, 24.0),
            "attack_ms" => {
                self.attack_ms = value.clamp(0.1, 200.0);
                self.update_coeffs();
            }
            "release_ms" => {
                self.release_ms = value.clamp(5.0, 2_000.0);
                self.update_coeffs();
            }
            "makeup_db" => {
                self.makeup_db = value.clamp(-12.0, 24.0);
                self.makeup_smoother
                    .set_target(db_to_linear(self.makeup_db));
            }
            _ => return false,
        }
        true
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "threshold_db" => Some(self.threshold_db),
            "ratio" => Some(self.ratio),
            "knee_db" => Some(self.knee_db),
            "attack_ms" => Some(self.attack_ms),
            "release_ms" => Some(self.release_ms),
            "makeup_db" => Some(self.makeup_db),
            _ => None,
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}
