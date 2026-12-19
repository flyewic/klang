//! Real-time safe ITU-R BS.1770 / EBU R128 K-weighted loudness auto-gain effect.

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectDescriptor, OnePoleSmoother, ParameterDescriptor, db_to_linear, exp_decay_coeff,
    linear_to_db, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAM_TARGET_LUFS: ParameterDescriptor = klang_dsp::builtin::LOUDNESS_TARGET_LUFS;
const PARAM_MAX_BOOST_DB: ParameterDescriptor = klang_dsp::builtin::LOUDNESS_MAX_BOOST_DB;

/// Static descriptor for [`LoudnessEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::LOUDNESS_DESCRIPTOR;

/// Real-time safe EBU R128 K-weighted automatic loudness normalizer.
#[derive(Debug, Clone)]
pub struct LoudnessEffect {
    target_lufs: f32,
    max_boost_db: f32,
    target_linear_scale: f32,
    min_gain_linear: f32,
    max_gain_linear: f32,
    gate_energy_linear: f32,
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
            target_linear_scale: 1.0,
            min_gain_linear: db_to_linear(-24.0),
            max_gain_linear: 1.0,
            gate_energy_linear: 1.0,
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

    fn update_target(&mut self) {
        // measured_lufs = -0.691 + 10 log10(mean_sq); desired linear gain is
        // 10^((target_lufs + 0.691) / 20) / sqrt(mean_sq), with the -24 dB .. max boost clamp.
        self.target_linear_scale = db_to_linear(self.target_lufs + 0.691);
        self.min_gain_linear = db_to_linear(-24.0);
        self.max_gain_linear = db_to_linear(self.max_boost_db);
        // Gate silence below -70 LUFS so the noise floor is not boosted.
        self.gate_energy_linear = 10.0_f32.powf((-70.0 + 0.691) * 0.1);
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
        self.update_target();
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
        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        let ch_count = chans.len().min(klang_dsp::MAX_AUDIO_CHANNELS);
        let mut last_gain = 1.0_f32;

        for frame_idx in 0..frames {
            let mut energy = 0.0_f32;
            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    let x = sanitize_sample(*sample);
                    *sample = x;
                    // Sidechain K-weighting measurement (ITU-R BS.1770-4 channel power sum).
                    let mut weighted = x;
                    self.k_shelf.process_channel(ch_idx, &mut weighted);
                    self.k_highpass.process_channel(ch_idx, &mut weighted);
                    energy += weighted * weighted;
                }
            }
            mean_sq = c * mean_sq + one_minus_c * energy;

            let desired_gain = if mean_sq > self.gate_energy_linear {
                (self.target_linear_scale / mean_sq.sqrt())
                    .clamp(self.min_gain_linear, self.max_gain_linear)
            } else {
                1.0
            };
            self.gain_smoother.set_target(desired_gain);
            let gain = self.gain_smoother.next_sample();
            last_gain = gain;

            for ch in chans.iter_mut().take(ch_count) {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample *= gain;
                }
            }
        }

        self.mean_sq = if mean_sq < 1e-18 { 0.0 } else { mean_sq };
        self.last_gr_db = linear_to_db(last_gain).min(0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "target_lufs" => {
                self.target_lufs = PARAM_TARGET_LUFS.clamp(value);
                self.update_target();
                true
            }
            "max_boost_db" => {
                self.max_boost_db = PARAM_MAX_BOOST_DB.clamp(value);
                self.update_target();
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
