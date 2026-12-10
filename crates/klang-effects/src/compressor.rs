//! Soft-knee dynamic range compressor implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    EnvelopeFollower, OnePoleSmoother, ParameterDescriptor, ParameterUnit, db_to_linear,
    linear_to_db, sanitize_sample, sanitize_sample_rate,
};

const PARAM_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -60.0,
    max: 0.0,
    default: -18.0,
    unit: ParameterUnit::Decibels,
};
const PARAM_RATIO: ParameterDescriptor = ParameterDescriptor {
    id: "ratio",
    name: "Ratio",
    min: 1.0,
    max: 20.0,
    default: 4.0,
    unit: ParameterUnit::Ratio,
};
const PARAM_KNEE_DB: ParameterDescriptor = ParameterDescriptor {
    id: "knee_db",
    name: "Knee",
    min: 0.0,
    max: 24.0,
    default: 6.0,
    unit: ParameterUnit::Decibels,
};
const PARAM_ATTACK_MS: ParameterDescriptor = ParameterDescriptor {
    id: "attack_ms",
    name: "Attack",
    min: 0.1,
    max: 200.0,
    default: 10.0,
    unit: ParameterUnit::Milliseconds,
};
const PARAM_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 5.0,
    max: 2_000.0,
    default: 100.0,
    unit: ParameterUnit::Milliseconds,
};
const PARAM_MAKEUP_DB: ParameterDescriptor = ParameterDescriptor {
    id: "makeup_db",
    name: "Makeup Gain",
    min: -12.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

const PARAMETERS: &[ParameterDescriptor] = &[
    PARAM_THRESHOLD_DB,
    PARAM_RATIO,
    PARAM_KNEE_DB,
    PARAM_ATTACK_MS,
    PARAM_RELEASE_MS,
    PARAM_MAKEUP_DB,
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
    envelope: EnvelopeFollower,
    last_gr_db: f32,
}

impl Default for CompressorEffect {
    fn default() -> Self {
        Self::new(
            PARAM_THRESHOLD_DB.default,
            PARAM_RATIO.default,
            PARAM_KNEE_DB.default,
            PARAM_ATTACK_MS.default,
            PARAM_RELEASE_MS.default,
            PARAM_MAKEUP_DB.default,
        )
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
        let makeup = PARAM_MAKEUP_DB.sanitize(makeup_db);
        let ratio = PARAM_RATIO.sanitize(ratio);
        let mut comp = Self {
            threshold_db: PARAM_THRESHOLD_DB.sanitize(threshold_db),
            ratio,
            inv_ratio: 1.0 / ratio,
            knee_db: PARAM_KNEE_DB.sanitize(knee_db),
            attack_ms: PARAM_ATTACK_MS.sanitize(attack_ms),
            release_ms: PARAM_RELEASE_MS.sanitize(release_ms),
            makeup_db: makeup,
            makeup_smoother: OnePoleSmoother::new(db_to_linear(makeup), 5.0),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            envelope: EnvelopeFollower::default(),
            last_gr_db: 0.0,
        };
        comp.makeup_smoother.prepare(DEFAULT_SAMPLE_RATE_F32);
        comp.update_coeffs();
        comp
    }

    fn update_coeffs(&mut self) {
        self.envelope
            .set_times(self.attack_ms, self.release_ms, self.sample_rate_hz);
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
        self.envelope.reset();
        self.last_gr_db = 0.0;
        self.makeup_smoother.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let mut env = self.envelope;
        let mut min_gr_db = 0.0_f32;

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
            // Smooth the linear peak envelope before converting to dB so waveform zero-crossings
            // do not cause 2x-frequency gain ripple.
            let env_lin = env.process_sample(peak);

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
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample *= gain;
                }
            }
        }

        env.flush_denormals();
        self.envelope = env;
        self.last_gr_db = min_gr_db.min(0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "threshold_db" => self.threshold_db = PARAM_THRESHOLD_DB.clamp(value),
            "ratio" => {
                self.ratio = PARAM_RATIO.clamp(value);
                self.inv_ratio = 1.0 / self.ratio;
            }
            "knee_db" => self.knee_db = PARAM_KNEE_DB.clamp(value),
            "attack_ms" => {
                self.attack_ms = PARAM_ATTACK_MS.clamp(value);
                self.update_coeffs();
            }
            "release_ms" => {
                self.release_ms = PARAM_RELEASE_MS.clamp(value);
                self.update_coeffs();
            }
            "makeup_db" => {
                self.makeup_db = PARAM_MAKEUP_DB.clamp(value);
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
