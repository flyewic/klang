//! Real-time safe 3-band Linkwitz-Riley multiband compressor.

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectCategory, EffectDescriptor, EnvelopeFollower, ParameterDescriptor, ParameterUnit,
    db_to_linear, linear_to_db, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAM_LOW_CROSSOVER_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "low_crossover_hz",
    name: "Low Crossover",
    min: 60.0,
    max: 1_000.0,
    default: 250.0,
    unit: ParameterUnit::Hertz,
};

const PARAM_HIGH_CROSSOVER_HZ: ParameterDescriptor = ParameterDescriptor {
    id: "high_crossover_hz",
    name: "High Crossover",
    min: 1_000.0,
    max: 12_000.0,
    default: 3_000.0,
    unit: ParameterUnit::Hertz,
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
    default: 3.0,
    unit: ParameterUnit::Ratio,
};

const PARAM_MAKEUP_DB: ParameterDescriptor = ParameterDescriptor {
    id: "makeup_db",
    name: "Makeup Gain",
    min: -12.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

const PARAMS: &[ParameterDescriptor] = &[
    PARAM_LOW_CROSSOVER_HZ,
    PARAM_HIGH_CROSSOVER_HZ,
    PARAM_THRESHOLD_DB,
    PARAM_RATIO,
    PARAM_MAKEUP_DB,
];

/// Static descriptor for [`MultibandCompressorEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "multiband_compressor",
    name: "Multiband Compressor",
    category: EffectCategory::Dynamics,
    parameters: PARAMS,
};

/// Real-time safe 3-band Linkwitz-Riley (LR4) multiband compressor.
#[derive(Debug, Clone)]
pub struct MultibandCompressorEffect {
    low_crossover_hz: f32,
    high_crossover_hz: f32,
    threshold_db: f32,
    ratio: f32,
    makeup_db: f32,
    sample_rate_hz: f32,
    // Cascaded 2nd-order Butterworth pairs form LR4 crossovers (flat magnitude sum).
    low_lp1: BiquadFilter,
    low_lp2: BiquadFilter,
    low_ap: BiquadFilter,
    low_hp1: BiquadFilter,
    low_hp2: BiquadFilter,
    high_lp1: BiquadFilter,
    high_lp2: BiquadFilter,
    high_hp1: BiquadFilter,
    high_hp2: BiquadFilter,
    env_low: EnvelopeFollower,
    env_mid: EnvelopeFollower,
    env_high: EnvelopeFollower,
    last_gr_db: f32,
}

impl Default for MultibandCompressorEffect {
    fn default() -> Self {
        Self::new(
            PARAM_LOW_CROSSOVER_HZ.default,
            PARAM_HIGH_CROSSOVER_HZ.default,
            PARAM_THRESHOLD_DB.default,
            PARAM_RATIO.default,
            PARAM_MAKEUP_DB.default,
        )
    }
}

impl MultibandCompressorEffect {
    /// Creates a 3-band LR4 multiband compressor.
    pub fn new(
        low_crossover_hz: f32,
        high_crossover_hz: f32,
        threshold_db: f32,
        ratio: f32,
        makeup_db: f32,
    ) -> Self {
        let mut fx = Self {
            low_crossover_hz: sanitize_param(
                low_crossover_hz,
                PARAM_LOW_CROSSOVER_HZ.default,
                PARAM_LOW_CROSSOVER_HZ.min,
                PARAM_LOW_CROSSOVER_HZ.max,
            ),
            high_crossover_hz: sanitize_param(
                high_crossover_hz,
                PARAM_HIGH_CROSSOVER_HZ.default,
                PARAM_HIGH_CROSSOVER_HZ.min,
                PARAM_HIGH_CROSSOVER_HZ.max,
            ),
            threshold_db: sanitize_param(
                threshold_db,
                PARAM_THRESHOLD_DB.default,
                PARAM_THRESHOLD_DB.min,
                PARAM_THRESHOLD_DB.max,
            ),
            ratio: sanitize_param(ratio, PARAM_RATIO.default, PARAM_RATIO.min, PARAM_RATIO.max),
            makeup_db: sanitize_param(
                makeup_db,
                PARAM_MAKEUP_DB.default,
                PARAM_MAKEUP_DB.min,
                PARAM_MAKEUP_DB.max,
            ),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            low_lp1: BiquadFilter::default(),
            low_lp2: BiquadFilter::default(),
            low_ap: BiquadFilter::default(),
            low_hp1: BiquadFilter::default(),
            low_hp2: BiquadFilter::default(),
            high_lp1: BiquadFilter::default(),
            high_lp2: BiquadFilter::default(),
            high_hp1: BiquadFilter::default(),
            high_hp2: BiquadFilter::default(),
            env_low: EnvelopeFollower::default(),
            env_mid: EnvelopeFollower::default(),
            env_high: EnvelopeFollower::default(),
            last_gr_db: 0.0,
        };
        fx.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        fx
    }

    fn update_filters(&mut self) {
        let low_f = self.low_crossover_hz.min(self.high_crossover_hz * 0.8);
        let high_f = self.high_crossover_hz.max(low_f * 1.25);
        let q = std::f32::consts::FRAC_1_SQRT_2;

        let lp_low = BiquadCoeffs::design(BiquadKind::LowPass, self.sample_rate_hz, low_f, q, 0.0);
        let hp_low = BiquadCoeffs::design(BiquadKind::HighPass, self.sample_rate_hz, low_f, q, 0.0);
        let lp_hi = BiquadCoeffs::design(BiquadKind::LowPass, self.sample_rate_hz, high_f, q, 0.0);
        let hp_hi = BiquadCoeffs::design(BiquadKind::HighPass, self.sample_rate_hz, high_f, q, 0.0);

        self.low_lp1.set_coeffs(lp_low);
        self.low_lp2.set_coeffs(lp_low);
        self.low_ap
            .set_coeffs(allpass_coeffs(self.sample_rate_hz, high_f, q));
        self.low_hp1.set_coeffs(hp_low);
        self.low_hp2.set_coeffs(hp_low);
        self.high_lp1.set_coeffs(lp_hi);
        self.high_lp2.set_coeffs(lp_hi);
        self.high_hp1.set_coeffs(hp_hi);
        self.high_hp2.set_coeffs(hp_hi);

        self.env_low.set_times(15.0, 180.0, self.sample_rate_hz);
        self.env_mid.set_times(8.0, 120.0, self.sample_rate_hz);
        self.env_high.set_times(4.0, 80.0, self.sample_rate_hz);
    }

    #[inline]
    fn band_gain(&self, env_level: f32) -> (f32, f32) {
        let level_db = linear_to_db(env_level);
        if level_db <= self.threshold_db {
            return (1.0, 0.0);
        }
        let over = level_db - self.threshold_db;
        let gr_db = -(over - over / self.ratio);
        (db_to_linear(gr_db), gr_db)
    }
}

impl AudioEffect for MultibandCompressorEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_filters();
    }

    fn reset(&mut self) {
        self.low_lp1.reset();
        self.low_lp2.reset();
        self.low_ap.reset();
        self.low_hp1.reset();
        self.low_hp2.reset();
        self.high_lp1.reset();
        self.high_lp2.reset();
        self.high_hp1.reset();
        self.high_hp2.reset();
        self.env_low.reset();
        self.env_mid.reset();
        self.env_high.reset();
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let makeup = db_to_linear(self.makeup_db);
        let mut worst_gr = 0.0_f32;

        for (l, r) in buffer.iter_frames_mut() {
            let xl = sanitize_sample(*l);
            let xr = sanitize_sample(*r);

            // Split low vs mid+high; phase-align low band with a matching 2nd-order all-pass at high_f.
            let (mut lo_l, mut lo_r) = (xl, xr);
            self.low_lp1.process_stereo(&mut lo_l, &mut lo_r);
            self.low_lp2.process_stereo(&mut lo_l, &mut lo_r);
            self.low_ap.process_stereo(&mut lo_l, &mut lo_r);

            let (mut mh_l, mut mh_r) = (xl, xr);
            self.low_hp1.process_stereo(&mut mh_l, &mut mh_r);
            self.low_hp2.process_stereo(&mut mh_l, &mut mh_r);

            // Split mid vs high
            let (mut mid_l, mut mid_r) = (mh_l, mh_r);
            self.high_lp1.process_stereo(&mut mid_l, &mut mid_r);
            self.high_lp2.process_stereo(&mut mid_l, &mut mid_r);

            let (mut hi_l, mut hi_r) = (mh_l, mh_r);
            self.high_hp1.process_stereo(&mut hi_l, &mut hi_r);
            self.high_hp2.process_stereo(&mut hi_l, &mut hi_r);

            let e_lo = self.env_low.process_sample(lo_l.abs().max(lo_r.abs()));
            let e_mid = self.env_mid.process_sample(mid_l.abs().max(mid_r.abs()));
            let e_hi = self.env_high.process_sample(hi_l.abs().max(hi_r.abs()));

            let (gain_lo, red_lo) = self.band_gain(e_lo);
            let (gain_mid, red_mid) = self.band_gain(e_mid);
            let (gain_hi, red_hi) = self.band_gain(e_hi);
            worst_gr = worst_gr.min(red_lo.min(red_mid).min(red_hi));

            *l = (lo_l * gain_lo + mid_l * gain_mid + hi_l * gain_hi) * makeup;
            *r = (lo_r * gain_lo + mid_r * gain_mid + hi_r * gain_hi) * makeup;
        }

        self.env_low.flush_denormals();
        self.env_mid.flush_denormals();
        self.env_high.flush_denormals();
        self.last_gr_db = worst_gr;
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "low_crossover_hz" => {
                self.low_crossover_hz = PARAM_LOW_CROSSOVER_HZ.clamp(value);
                self.update_filters();
                true
            }
            "high_crossover_hz" => {
                self.high_crossover_hz = PARAM_HIGH_CROSSOVER_HZ.clamp(value);
                self.update_filters();
                true
            }
            "threshold_db" => {
                self.threshold_db = PARAM_THRESHOLD_DB.clamp(value);
                true
            }
            "ratio" => {
                self.ratio = PARAM_RATIO.clamp(value);
                true
            }
            "makeup_db" => {
                self.makeup_db = PARAM_MAKEUP_DB.clamp(value);
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "low_crossover_hz" => Some(self.low_crossover_hz),
            "high_crossover_hz" => Some(self.high_crossover_hz),
            "threshold_db" => Some(self.threshold_db),
            "ratio" => Some(self.ratio),
            "makeup_db" => Some(self.makeup_db),
            _ => None,
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}

/// 2nd-order RBJ all-pass matching the phase of a Linkwitz-Riley 4th-order crossover at `freq_hz`.
fn allpass_coeffs(sample_rate_hz: f32, freq_hz: f32, q: f32) -> BiquadCoeffs {
    let f = freq_hz.clamp(10.0, sample_rate_hz * 0.45);
    let w0 = std::f32::consts::TAU * f / sample_rate_hz;
    let cos_w0 = w0.cos();
    let alpha = w0.sin() / (2.0 * q.max(0.05));
    let a0 = 1.0 + alpha;
    BiquadCoeffs {
        b0: (1.0 - alpha) / a0,
        b1: (-2.0 * cos_w0) / a0,
        b2: (1.0 + alpha) / a0,
        a1: (-2.0 * cos_w0) / a0,
        a2: (1.0 - alpha) / a0,
    }
}
