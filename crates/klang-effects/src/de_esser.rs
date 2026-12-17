//! Split-band vocal de-esser implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectDescriptor, EnvelopeFollower, ParameterDescriptor, db_to_linear, sanitize_sample,
    sanitize_sample_rate,
};

use crate::fast_math::{fast_db_to_linear, fast_linear_to_db};

const PARAM_FREQ_HZ: ParameterDescriptor = klang_dsp::builtin::DE_ESSER_FREQ_HZ;
const PARAM_THRESHOLD_DB: ParameterDescriptor = klang_dsp::builtin::DE_ESSER_THRESHOLD_DB;
const PARAM_RATIO: ParameterDescriptor = klang_dsp::builtin::DE_ESSER_RATIO;
const PARAM_MAX_REDUCTION_DB: ParameterDescriptor = klang_dsp::builtin::DE_ESSER_MAX_REDUCTION_DB;

/// Static descriptor for [`DeEsserEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::DE_ESSER_DESCRIPTOR;

/// Real-time safe split-band de-esser using a stereo sidechain sibilance bandpass detector,
/// linear peak envelope follower, and a phase-coherent 2nd-order Linkwitz-Riley
/// (`Q = 0.5`, `LP - hi_gain * HP`) crossover.
#[derive(Debug, Clone)]
pub struct DeEsserEffect {
    freq_hz: f32,
    threshold_db: f32,
    threshold_linear: f32,
    inv_threshold_linear: f32,
    ratio: f32,
    slope: f32,
    max_reduction_db: f32,
    sample_rate_hz: f32,
    detector_bp: BiquadFilter,
    split_lp: BiquadFilter,
    split_hp: BiquadFilter,
    envelope: EnvelopeFollower,
    last_gr_db: f32,
}

impl Default for DeEsserEffect {
    fn default() -> Self {
        Self::new(
            PARAM_FREQ_HZ.default,
            PARAM_THRESHOLD_DB.default,
            PARAM_RATIO.default,
            PARAM_MAX_REDUCTION_DB.default,
        )
    }
}

impl DeEsserEffect {
    /// Creates a [`DeEsserEffect`] tuned to `freq_hz`, `threshold_db`, `ratio`, and `max_reduction_db`.
    pub fn new(freq_hz: f32, threshold_db: f32, ratio: f32, max_reduction_db: f32) -> Self {
        let ratio = PARAM_RATIO.sanitize(ratio);
        let mut de = Self {
            freq_hz: PARAM_FREQ_HZ.sanitize(freq_hz),
            threshold_db: PARAM_THRESHOLD_DB.sanitize(threshold_db),
            threshold_linear: 1.0,
            inv_threshold_linear: 1.0,
            ratio,
            slope: 0.0,
            max_reduction_db: PARAM_MAX_REDUCTION_DB.sanitize(max_reduction_db),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            detector_bp: BiquadFilter::default(),
            split_lp: BiquadFilter::default(),
            split_hp: BiquadFilter::default(),
            envelope: EnvelopeFollower::default(),
            last_gr_db: 0.0,
        };
        de.update_filters();
        de.update_gain_consts();
        de
    }

    fn update_gain_consts(&mut self) {
        let threshold_linear = db_to_linear(self.threshold_db);
        self.threshold_linear = threshold_linear;
        self.inv_threshold_linear = 1.0 / threshold_linear.max(1e-12);
        self.slope = 1.0 / self.ratio - 1.0;
    }

    fn update_filters(&mut self) {
        let sr = sanitize_sample_rate(self.sample_rate_hz);
        self.envelope.set_times(1.0, 40.0, sr);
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
        self.update_gain_consts();
    }

    fn reset(&mut self) {
        self.detector_bp.reset();
        self.split_lp.reset();
        self.split_hp.reset();
        self.envelope.reset();
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let threshold_linear = self.threshold_linear;
        let inv_threshold_linear = self.inv_threshold_linear;
        let slope = self.slope;
        let max_red = -self.max_reduction_db;
        let mut env = self.envelope;
        let mut min_gr = 0.0_f32;

        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        let ch_count = chans.len().min(klang_dsp::MAX_AUDIO_CHANNELS);

        for frame_idx in 0..frames {
            let mut sib_peak = 0.0_f32;
            let mut raw = [0.0_f32; klang_dsp::MAX_AUDIO_CHANNELS];
            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                let s = ch.get(frame_idx).copied().map_or(0.0, sanitize_sample);
                if let Some(slot) = raw.get_mut(ch_idx) {
                    *slot = s;
                }
                let mut sib = s;
                self.detector_bp.process_channel(ch_idx, &mut sib);
                sib_peak = sib_peak.max(sib.abs());
            }
            let env_lin = env.process_sample(sib_peak);

            let gr_db = if env_lin > threshold_linear {
                let over_db = fast_linear_to_db(env_lin * inv_threshold_linear);
                (over_db * slope).clamp(max_red, 0.0)
            } else {
                0.0
            };
            if gr_db < min_gr {
                min_gr = gr_db;
            }

            let hi_gain = if gr_db < -1e-4 {
                fast_db_to_linear(gr_db)
            } else {
                1.0
            };

            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                let base = raw.get(ch_idx).copied().unwrap_or(0.0);
                let mut lo = base;
                self.split_lp.process_channel(ch_idx, &mut lo);
                let mut hi = base;
                self.split_hp.process_channel(ch_idx, &mut hi);
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = lo - hi * hi_gain;
                }
            }
        }

        env.flush_denormals();
        self.envelope = env;
        self.last_gr_db = min_gr.min(0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "freq_hz" => {
                self.freq_hz = PARAM_FREQ_HZ.clamp(value);
                self.update_filters();
            }
            "threshold_db" => {
                self.threshold_db = PARAM_THRESHOLD_DB.clamp(value);
                self.update_gain_consts();
            }
            "ratio" => {
                self.ratio = PARAM_RATIO.clamp(value);
                self.update_gain_consts();
            }
            "max_reduction_db" => self.max_reduction_db = PARAM_MAX_REDUCTION_DB.clamp(value),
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
