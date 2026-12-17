//! Real-time safe Linkwitz-Riley 4th-order (LR4, 24 dB/oct) 2-way active crossover.
//!
//! On 4..=8 channel buffers (e.g. quad / 2.2 sub+mains / bi-amped monitors), splits the stereo
//! input (`ch 0..2`) into low-passed output on `ch 0..2` and high-passed output on `ch 2..4`.
//! On stereo (2-channel) buffers, re-sums the low and high bands with their independent trim
//! gains and optional high-band polarity inversion.

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectDescriptor, ParameterDescriptor, db_to_linear, sanitize_param, sanitize_sample,
    sanitize_sample_rate,
};

const BUTTERWORTH_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

const PARAM_CROSSOVER_HZ: ParameterDescriptor = klang_dsp::builtin::CROSSOVER_CROSSOVER_HZ;
const PARAM_LOW_GAIN_DB: ParameterDescriptor = klang_dsp::builtin::CROSSOVER_LOW_GAIN_DB;
const PARAM_HIGH_GAIN_DB: ParameterDescriptor = klang_dsp::builtin::CROSSOVER_HIGH_GAIN_DB;

/// Static descriptor for [`CrossoverEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::CROSSOVER_DESCRIPTOR;

/// Real-time safe LR4 (24 dB/oct) 2-way active speaker crossover.
#[derive(Debug, Clone)]
pub struct CrossoverEffect {
    crossover_hz: f32,
    low_gain_db: f32,
    high_gain_db: f32,
    invert_high: bool,
    sample_rate_hz: f32,
    lp1: BiquadFilter,
    lp2: BiquadFilter,
    hp1: BiquadFilter,
    hp2: BiquadFilter,
}

impl Default for CrossoverEffect {
    fn default() -> Self {
        Self::new(
            PARAM_CROSSOVER_HZ.default,
            PARAM_LOW_GAIN_DB.default,
            PARAM_HIGH_GAIN_DB.default,
            false,
        )
    }
}

impl CrossoverEffect {
    /// Creates an LR4 2-way crossover at `crossover_hz` with independent low/high trims.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "mirrors DspEffectParams::Crossover constructor signature"
    )]
    pub fn new(crossover_hz: f32, low_gain_db: f32, high_gain_db: f32, invert_high: bool) -> Self {
        let mut fx = Self {
            crossover_hz: sanitize_param(
                crossover_hz,
                PARAM_CROSSOVER_HZ.default,
                PARAM_CROSSOVER_HZ.min,
                PARAM_CROSSOVER_HZ.max,
            ),
            low_gain_db: sanitize_param(
                low_gain_db,
                PARAM_LOW_GAIN_DB.default,
                PARAM_LOW_GAIN_DB.min,
                PARAM_LOW_GAIN_DB.max,
            ),
            high_gain_db: sanitize_param(
                high_gain_db,
                PARAM_HIGH_GAIN_DB.default,
                PARAM_HIGH_GAIN_DB.min,
                PARAM_HIGH_GAIN_DB.max,
            ),
            invert_high,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            lp1: BiquadFilter::default(),
            lp2: BiquadFilter::default(),
            hp1: BiquadFilter::default(),
            hp2: BiquadFilter::default(),
        };
        fx.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        fx
    }

    fn update_filters(&mut self) {
        let lp = BiquadCoeffs::design(
            BiquadKind::LowPass,
            self.sample_rate_hz,
            self.crossover_hz,
            BUTTERWORTH_Q,
            0.0,
        );
        let hp = BiquadCoeffs::design(
            BiquadKind::HighPass,
            self.sample_rate_hz,
            self.crossover_hz,
            BUTTERWORTH_Q,
            0.0,
        );
        self.lp1.set_coeffs(lp);
        self.lp2.set_coeffs(lp);
        self.hp1.set_coeffs(hp);
        self.hp2.set_coeffs(hp);
    }
}

impl AudioEffect for CrossoverEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_filters();
    }

    fn reset(&mut self) {
        self.lp1.reset();
        self.lp2.reset();
        self.hp1.reset();
        self.hp2.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let low_gain = db_to_linear(self.low_gain_db);
        let high_sign = if self.invert_high { -1.0 } else { 1.0 };
        let high_gain = db_to_linear(self.high_gain_db) * high_sign;
        let chans = buffer.channels_mut();

        if chans.len() >= 4 {
            // Split stereo input (ch 0..2) into low band (ch 0..2) and high band (ch 2..4).
            let (split, extra) = chans.split_at_mut(4);
            let (low_pair, high_pair) = split.split_at_mut(2);
            let Some((ch0, rest0)) = low_pair.split_first_mut() else {
                return;
            };
            let Some(ch1) = rest0.first_mut() else {
                return;
            };
            let Some((ch2, rest2)) = high_pair.split_first_mut() else {
                return;
            };
            let Some(ch3) = rest2.first_mut() else {
                return;
            };
            for (((s0, s1), s2), s3) in ch0
                .iter_mut()
                .zip(ch1.iter_mut())
                .zip(ch2.iter_mut())
                .zip(ch3.iter_mut())
            {
                let xl = sanitize_sample(*s0);
                let xr = sanitize_sample(*s1);

                let (mut lo_l, mut lo_r) = (xl, xr);
                self.lp1.process_stereo(&mut lo_l, &mut lo_r);
                self.lp2.process_stereo(&mut lo_l, &mut lo_r);

                let (mut hi_l, mut hi_r) = (xl, xr);
                self.hp1.process_stereo(&mut hi_l, &mut hi_r);
                self.hp2.process_stereo(&mut hi_l, &mut hi_r);

                *s0 = lo_l * low_gain;
                *s1 = lo_r * low_gain;
                *s2 = hi_l * high_gain;
                *s3 = hi_r * high_gain;
            }
            for channel in extra {
                for sample in &mut **channel {
                    *sample = sanitize_sample(*sample);
                }
            }
            return;
        }

        let Some((first, tail)) = chans.split_first_mut() else {
            return;
        };
        if let Some(second) = tail.first_mut() {
            // Stereo fallback: split and re-sum with independent low/high trims.
            for (l, r) in first.iter_mut().zip(second.iter_mut()) {
                let xl = sanitize_sample(*l);
                let xr = sanitize_sample(*r);

                let (mut lo_l, mut lo_r) = (xl, xr);
                self.lp1.process_stereo(&mut lo_l, &mut lo_r);
                self.lp2.process_stereo(&mut lo_l, &mut lo_r);

                let (mut hi_l, mut hi_r) = (xl, xr);
                self.hp1.process_stereo(&mut hi_l, &mut hi_r);
                self.hp2.process_stereo(&mut hi_l, &mut hi_r);

                *l = lo_l * low_gain + hi_l * high_gain;
                *r = lo_r * low_gain + hi_r * high_gain;
            }
            for extra in tail.iter_mut().skip(1) {
                for sample in &mut **extra {
                    *sample = sanitize_sample(*sample);
                }
            }
        } else {
            // Mono fallback: re-sum the low and high bands on channel 0.
            for sample in &mut **first {
                let x = sanitize_sample(*sample);
                let (mut lo, mut hi) = (x, x);
                self.lp1.process_channel(0, &mut lo);
                self.lp2.process_channel(0, &mut lo);
                self.hp1.process_channel(0, &mut hi);
                self.hp2.process_channel(0, &mut hi);
                *sample = lo * low_gain + hi * high_gain;
            }
        }
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "crossover_hz" => {
                self.crossover_hz = PARAM_CROSSOVER_HZ.clamp(value);
                self.update_filters();
                true
            }
            "low_gain_db" => {
                self.low_gain_db = PARAM_LOW_GAIN_DB.clamp(value);
                true
            }
            "high_gain_db" => {
                self.high_gain_db = PARAM_HIGH_GAIN_DB.clamp(value);
                true
            }
            "invert_high" => {
                self.invert_high = value >= 0.5;
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "crossover_hz" => Some(self.crossover_hz),
            "low_gain_db" => Some(self.low_gain_db),
            "high_gain_db" => Some(self.high_gain_db),
            "invert_high" => Some(if self.invert_high { 1.0 } else { 0.0 }),
            _ => None,
        }
    }
}
