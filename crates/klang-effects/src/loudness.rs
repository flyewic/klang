//! Real-time safe ITU-R BS.1770 / EBU R128 K-weighted loudness auto-gain effect.

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectCategory, EffectDescriptor, OnePoleSmoother, ParameterDescriptor, ParameterUnit,
    db_to_linear, exp_decay_coeff, linear_to_db, sanitize_param, sanitize_sample,
    sanitize_sample_rate,
};

const PARAM_TARGET_LUFS: ParameterDescriptor = ParameterDescriptor {
    id: "target_lufs",
    name: "Target Loudness",
    min: -36.0,
    max: -6.0,
    default: -16.0,
    unit: ParameterUnit::Decibels,
};

const PARAM_MAX_BOOST_DB: ParameterDescriptor = ParameterDescriptor {
    id: "max_boost_db",
    name: "Max Boost",
    min: 0.0,
    max: 18.0,
    default: 9.0,
    unit: ParameterUnit::Decibels,
};

const PARAMS: &[ParameterDescriptor] = &[PARAM_TARGET_LUFS, PARAM_MAX_BOOST_DB];

/// Static descriptor for [`LoudnessEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "loudness",
    name: "Loudness Auto-Gain",
    category: EffectCategory::Dynamics,
    parameters: PARAMS,
};

/// Real-time safe EBU R128 K-weighted automatic loudness normalizer.
#[derive(Debug, Clone)]
pub struct LoudnessEffect {
    target_lufs: f32,
    max_boost_db: f32,
    sample_rate_hz: f32,
    k_shelf: BiquadFilter,
    k_highpass: BiquadFilter,
    mean_sq: f32,
    rms_coeff: f32,
    gain_smoother: OnePoleSmoother,
    last_gr_db: f32,
}

impl Default for LoudnessEffect {
    fn default() -> Self {
        Self::new(PARAM_TARGET_LUFS.default, PARAM_MAX_BOOST_DB.default)
    }
}

impl LoudnessEffect {
    /// Creates an EBU R128 loudness auto-gain processor targeting `target_lufs` with gain
    /// capped at `max_boost_db`.
    pub fn new(target_lufs: f32, max_boost_db: f32) -> Self {
        let mut fx = Self {
            target_lufs: sanitize_param(
                target_lufs,
                PARAM_TARGET_LUFS.default,
                PARAM_TARGET_LUFS.min,
                PARAM_TARGET_LUFS.max,
            ),
            max_boost_db: sanitize_param(
                max_boost_db,
                PARAM_MAX_BOOST_DB.default,
                PARAM_MAX_BOOST_DB.min,
                PARAM_MAX_BOOST_DB.max,
            ),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            k_shelf: BiquadFilter::default(),
            k_highpass: BiquadFilter::default(),
            mean_sq: 0.0,
            rms_coeff: 0.0,
            gain_smoother: OnePoleSmoother::new(1.0, 250.0),
            last_gr_db: 0.0,
        };
        fx.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        fx
    }

    fn update_filters(&mut self) {
        // ITU-R BS.1770 K-weighting approximation: +4 dB high-shelf @ 1500 Hz + 38 Hz HPF.
        self.k_shelf.set_coeffs(BiquadCoeffs::design(
            BiquadKind::HighShelf,
            self.sample_rate_hz,
            1_500.0,
            0.707,
            4.0,
        ));
        self.k_highpass.set_coeffs(BiquadCoeffs::design(
            BiquadKind::HighPass,
            self.sample_rate_hz,
            38.0,
            0.5,
            0.0,
        ));
        // 400 ms momentary loudness integration window.
        self.rms_coeff = exp_decay_coeff(400.0, self.sample_rate_hz);
        self.gain_smoother.prepare(self.sample_rate_hz);
    }
}

impl AudioEffect for LoudnessEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_filters();
    }

    fn reset(&mut self) {
        self.k_shelf.reset();
        self.k_highpass.reset();
        self.mean_sq = 0.0;
        self.gain_smoother.reset();
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let c = self.rms_coeff;
        let one_minus_c = 1.0 - c;
        let mut mean_sq = self.mean_sq;

        for (l, r) in buffer.iter_frames_mut() {
            let xl = sanitize_sample(*l);
            let xr = sanitize_sample(*r);

            // Sidechain K-weighting measurement (ITU-R BS.1770-4 stereo channel sum: G_L = G_R = 1.0).
            let (mut kl, mut kr) = (xl, xr);
            self.k_shelf.process_stereo(&mut kl, &mut kr);
            self.k_highpass.process_stereo(&mut kl, &mut kr);
            let energy = kl * kl + kr * kr;
            mean_sq = c * mean_sq + one_minus_c * energy;

            // Gate silence below -70 LUFS so noise floor is not boosted.
            let measured_lufs = -0.691 + linear_to_db(mean_sq.max(0.0).sqrt());
            let desired_db = if measured_lufs > -70.0 {
                (self.target_lufs - measured_lufs).clamp(-24.0, self.max_boost_db)
            } else {
                0.0
            };
            self.gain_smoother.set_target(db_to_linear(desired_db));
            let g = self.gain_smoother.next_sample();
            *l = xl * g;
            *r = xr * g;
            self.last_gr_db = linear_to_db(g).min(0.0);
        }

        self.mean_sq = if mean_sq < 1e-18 { 0.0 } else { mean_sq };
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "target_lufs" => {
                self.target_lufs = PARAM_TARGET_LUFS.clamp(value);
                true
            }
            "max_boost_db" => {
                self.max_boost_db = PARAM_MAX_BOOST_DB.clamp(value);
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "target_lufs" => Some(self.target_lufs),
            "max_boost_db" => Some(self.max_boost_db),
            _ => None,
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}
