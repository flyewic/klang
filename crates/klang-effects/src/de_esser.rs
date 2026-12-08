//! Split-band vocal de-esser implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectCategory, EffectDescriptor, ParameterDescriptor, ParameterUnit, db_to_linear,
    linear_to_db, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        id: "freq_hz",
        name: "Frequency",
        min: 2_000.0,
        max: 12_000.0,
        default: 6_500.0,
        unit: ParameterUnit::Hertz,
    },
    ParameterDescriptor {
        id: "threshold_db",
        name: "Threshold",
        min: -60.0,
        max: 0.0,
        default: -24.0,
        unit: ParameterUnit::Decibels,
    },
    ParameterDescriptor {
        id: "ratio",
        name: "Ratio",
        min: 1.0,
        max: 12.0,
        default: 4.0,
        unit: ParameterUnit::Ratio,
    },
    ParameterDescriptor {
        id: "max_reduction_db",
        name: "Max Reduction",
        min: 0.0,
        max: 24.0,
        default: 10.0,
        unit: ParameterUnit::Decibels,
    },
];

/// Static descriptor for [`DeEsserEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "de_esser",
    name: "De-Esser",
    category: EffectCategory::Dynamics,
    parameters: PARAMETERS,
};

/// Real-time safe split-band de-esser using a stereo sidechain sibilance bandpass detector,
/// linear peak envelope follower, and a phase-coherent 2nd-order Linkwitz-Riley
/// (`Q = 0.5`, `LP - hi_gain * HP`) crossover.
#[derive(Debug, Clone)]
pub struct DeEsserEffect {
    freq_hz: f32,
    threshold_db: f32,
    ratio: f32,
    inv_ratio: f32,
    max_reduction_db: f32,
    sample_rate_hz: f32,
    detector_bp: BiquadFilter,
    split_lp: BiquadFilter,
    split_hp: BiquadFilter,
    attack_coeff: f32,
    release_coeff: f32,
    env_linear: f32,
    last_gr_db: f32,
}

impl Default for DeEsserEffect {
    fn default() -> Self {
        Self::new(6_500.0, -24.0, 4.0, 10.0)
    }
}

impl DeEsserEffect {
    /// Creates a [`DeEsserEffect`] tuned to `freq_hz`, `threshold_db`, `ratio`, and `max_reduction_db`.
    pub fn new(freq_hz: f32, threshold_db: f32, ratio: f32, max_reduction_db: f32) -> Self {
        let ratio = sanitize_param(ratio, 4.0, 1.0, 12.0);
        let mut de = Self {
            freq_hz: sanitize_param(freq_hz, 6_500.0, 2_000.0, 12_000.0),
            threshold_db: sanitize_param(threshold_db, -24.0, -60.0, 0.0),
            ratio,
            inv_ratio: 1.0 / ratio,
            max_reduction_db: sanitize_param(max_reduction_db, 10.0, 0.0, 24.0),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            detector_bp: BiquadFilter::default(),
            split_lp: BiquadFilter::default(),
            split_hp: BiquadFilter::default(),
            attack_coeff: 0.0,
            release_coeff: 0.0,
            env_linear: 0.0,
            last_gr_db: 0.0,
        };
        de.update_filters();
        de
    }

    fn update_filters(&mut self) {
        let sr = sanitize_sample_rate(self.sample_rate_hz);
        self.attack_coeff = (-1.0 / (0.001 * sr)).exp();
        self.release_coeff = (-1.0 / (0.040 * sr)).exp();
        self.detector_bp.set_coeffs(BiquadCoeffs::design(
            BiquadKind::BandPass,
            sr,
            self.freq_hz,
            2.0,
            0.0,
        ));
        let crossover_hz = (self.freq_hz * 0.7).max(1_000.0);
        self.split_lp.set_coeffs(BiquadCoeffs::design(
            BiquadKind::LowPass,
            sr,
            crossover_hz,
            0.5,
            0.0,
        ));
        self.split_hp.set_coeffs(BiquadCoeffs::design(
            BiquadKind::HighPass,
            sr,
            crossover_hz,
            0.5,
            0.0,
        ));
    }
}

impl AudioEffect for DeEsserEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_filters();
    }

    fn reset(&mut self) {
        self.detector_bp.reset();
        self.split_lp.reset();
        self.split_hp.reset();
        self.env_linear = 0.0;
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let thresh = self.threshold_db;
        let slope = self.inv_ratio - 1.0;
        let max_red = -self.max_reduction_db;
        let att = self.attack_coeff;
        let rel = self.release_coeff;
        let mut env_lin = self.env_linear;
        let mut min_gr = 0.0_f32;

        for (left, right) in buffer.iter_frames_mut() {
            let l = sanitize_sample(*left);
            let r = sanitize_sample(*right);

            // Stereo sidechain detection prevents out-of-phase stereo sibilance cancellation.
            let mut sib_l = l;
            let mut sib_r = r;
            self.detector_bp.process_stereo(&mut sib_l, &mut sib_r);
            let sib_peak = sib_l.abs().max(sib_r.abs());
            let coeff = if sib_peak > env_lin { att } else { rel };
            env_lin = coeff * env_lin + (1.0 - coeff) * sib_peak;

            let gr_db = if env_lin > 1e-6 {
                let sib_db = linear_to_db(env_lin);
                if sib_db > thresh {
                    ((sib_db - thresh) * slope).clamp(max_red, 0.0)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            if gr_db < min_gr {
                min_gr = gr_db;
            }

            let mut lo_l = l;
            let mut lo_r = r;
            self.split_lp.process_stereo(&mut lo_l, &mut lo_r);

            let mut hi_l = l;
            let mut hi_r = r;
            self.split_hp.process_stereo(&mut hi_l, &mut hi_r);

            let hi_gain = if gr_db < -1e-4 {
                db_to_linear(gr_db)
            } else {
                1.0
            };
            *left = lo_l - hi_l * hi_gain;
            *right = lo_r - hi_r * hi_gain;
        }

        self.env_linear = if env_lin < 1e-12 { 0.0 } else { env_lin };
        self.last_gr_db = min_gr.min(0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "freq_hz" => {
                self.freq_hz = value.clamp(2_000.0, 12_000.0);
                self.update_filters();
            }
            "threshold_db" => self.threshold_db = value.clamp(-60.0, 0.0),
            "ratio" => {
                self.ratio = value.clamp(1.0, 12.0);
                self.inv_ratio = 1.0 / self.ratio;
            }
            "max_reduction_db" => self.max_reduction_db = value.clamp(0.0, 24.0),
            _ => return false,
        }
        true
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "freq_hz" => Some(self.freq_hz),
            "threshold_db" => Some(self.threshold_db),
            "ratio" => Some(self.ratio),
            "max_reduction_db" => Some(self.max_reduction_db),
            _ => None,
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}
