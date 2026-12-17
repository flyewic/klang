//! Real-time safe 3-band Linkwitz-Riley multiband compressor.

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectDescriptor, EnvelopeFollower, ParameterDescriptor, db_to_linear, sanitize_param,
    sanitize_sample, sanitize_sample_rate,
};

use crate::fast_math::{LOG2_TO_DB, fast_db_to_linear, fast_log2};

const PARAM_LOW_CROSSOVER_HZ: ParameterDescriptor =
    klang_dsp::builtin::MULTIBAND_COMPRESSOR_LOW_CROSSOVER_HZ;
const PARAM_HIGH_CROSSOVER_HZ: ParameterDescriptor =
    klang_dsp::builtin::MULTIBAND_COMPRESSOR_HIGH_CROSSOVER_HZ;
const PARAM_THRESHOLD_DB: ParameterDescriptor =
    klang_dsp::builtin::MULTIBAND_COMPRESSOR_THRESHOLD_DB;
const PARAM_RATIO: ParameterDescriptor = klang_dsp::builtin::MULTIBAND_COMPRESSOR_RATIO;
const PARAM_MAKEUP_DB: ParameterDescriptor = klang_dsp::builtin::MULTIBAND_COMPRESSOR_MAKEUP_DB;

/// Static descriptor for [`MultibandCompressorEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::MULTIBAND_COMPRESSOR_DESCRIPTOR;

/// Real-time safe 3-band Linkwitz-Riley (LR4) multiband compressor.
#[derive(Debug, Clone)]
pub struct MultibandCompressorEffect {
    low_crossover_hz: f32,
    high_crossover_hz: f32,
    threshold_db: f32,
    threshold_linear: f32,
    inv_threshold_linear: f32,
    ratio: f32,
    slope: f32,
    makeup_db: f32,
    makeup_linear: f32,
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
            threshold_linear: 1.0,
            inv_threshold_linear: 1.0,
            ratio: sanitize_param(ratio, PARAM_RATIO.default, PARAM_RATIO.min, PARAM_RATIO.max),
            slope: 0.0,
            makeup_db: sanitize_param(
                makeup_db,
                PARAM_MAKEUP_DB.default,
                PARAM_MAKEUP_DB.min,
                PARAM_MAKEUP_DB.max,
            ),
            makeup_linear: 1.0,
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
        self.update_dynamics();
    }

    fn update_dynamics(&mut self) {
        self.threshold_linear = db_to_linear(self.threshold_db);
        self.inv_threshold_linear = 1.0 / self.threshold_linear.max(1e-12);
        self.slope = 1.0 - 1.0 / self.ratio.max(1.0);
        self.makeup_linear = db_to_linear(self.makeup_db);
    }

    #[inline]
    fn band_gain(&self, env_level: f32) -> (f32, f32) {
        if env_level <= self.threshold_linear {
            return (1.0, 0.0);
        }
        let over_db = fast_log2(env_level * self.inv_threshold_linear) * LOG2_TO_DB;
        let gr_db = -over_db * self.slope;
        if gr_db < -1e-4 {
            (fast_db_to_linear(gr_db), gr_db)
        } else {
            (1.0, 0.0)
        }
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
        let makeup = self.makeup_linear;
        let mut worst_gr = 0.0_f32;
        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        let ch_count = chans.len().min(klang_dsp::MAX_AUDIO_CHANNELS);

        for frame_idx in 0..frames {
            let mut lo_band = [0.0_f32; klang_dsp::MAX_AUDIO_CHANNELS];
            let mut mid_band = [0.0_f32; klang_dsp::MAX_AUDIO_CHANNELS];
            let mut hi_band = [0.0_f32; klang_dsp::MAX_AUDIO_CHANNELS];

            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                let x = ch.get(frame_idx).copied().map_or(0.0, sanitize_sample);

                // Split low vs mid+high; phase-align low band with a matching 2nd-order all-pass.
                let mut lo = x;
                self.low_lp1.process_channel(ch_idx, &mut lo);
                self.low_lp2.process_channel(ch_idx, &mut lo);
                self.low_ap.process_channel(ch_idx, &mut lo);

                let mut mh = x;
                self.low_hp1.process_channel(ch_idx, &mut mh);
                self.low_hp2.process_channel(ch_idx, &mut mh);

                let mut mid = mh;
                self.high_lp1.process_channel(ch_idx, &mut mid);
                self.high_lp2.process_channel(ch_idx, &mut mid);

                let mut hi = mh;
                self.high_hp1.process_channel(ch_idx, &mut hi);
                self.high_hp2.process_channel(ch_idx, &mut hi);

                if let Some(slot) = lo_band.get_mut(ch_idx) {
                    *slot = lo;
                }
                if let Some(slot) = mid_band.get_mut(ch_idx) {
                    *slot = mid;
                }
                if let Some(slot) = hi_band.get_mut(ch_idx) {
                    *slot = hi;
                }
            }

            let mut peak_lo = 0.0_f32;
            let mut peak_mid = 0.0_f32;
            let mut peak_hi = 0.0_f32;
            for idx in 0..ch_count {
                let lo = lo_band.get(idx).copied().unwrap_or(0.0);
                let mid = mid_band.get(idx).copied().unwrap_or(0.0);
                let hi = hi_band.get(idx).copied().unwrap_or(0.0);
                peak_lo = peak_lo.max(lo.abs());
                peak_mid = peak_mid.max(mid.abs());
                peak_hi = peak_hi.max(hi.abs());
            }

            let e_lo = self.env_low.process_sample(peak_lo);
            let e_mid = self.env_mid.process_sample(peak_mid);
            let e_hi = self.env_high.process_sample(peak_hi);

            let (gain_lo, red_lo) = self.band_gain(e_lo);
            let (gain_mid, red_mid) = self.band_gain(e_mid);
            let (gain_hi, red_hi) = self.band_gain(e_hi);
            worst_gr = worst_gr.min(red_lo.min(red_mid).min(red_hi));

            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                let lo = lo_band.get(ch_idx).copied().unwrap_or(0.0);
                let mid = mid_band.get(ch_idx).copied().unwrap_or(0.0);
                let hi = hi_band.get(ch_idx).copied().unwrap_or(0.0);
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = (lo * gain_lo + mid * gain_mid + hi * gain_hi) * makeup;
                }
            }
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
                self.update_dynamics();
                true
            }
            "ratio" => {
                self.ratio = PARAM_RATIO.clamp(value);
                self.update_dynamics();
                true
            }
            "makeup_db" => {
                self.makeup_db = PARAM_MAKEUP_DB.clamp(value);
                self.update_dynamics();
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
