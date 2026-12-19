//! Real-time safe BS2B headphone crossfeed effect.
//!
//! Blends low-frequency content below `fcut_hz` across stereo channels at `-feed_db` while
//! preserving unity gain on mono signals and full stereo separation at high frequencies.

use std::f32::consts::TAU;

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectDescriptor, ParameterDescriptor,
    db_to_linear, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAM_FCUT_HZ: ParameterDescriptor = klang_dsp::builtin::CROSSFEED_FCUT_HZ;
const PARAM_FEED_DB: ParameterDescriptor = klang_dsp::builtin::CROSSFEED_FEED_DB;

/// Static descriptor for the built-in BS2B crossfeed effect.
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::CROSSFEED_DESCRIPTOR;

/// Real-time safe BS2B 1st-order headphone crossfeed network.
#[derive(Debug, Clone)]
pub struct CrossfeedEffect {
    fcut_hz: f32,
    feed_db: f32,
    sample_rate_hz: f32,
    lp_a: f32,
    lp_b: f32,
    feed_gain: f32,
    lp_l: f32,
    lp_r: f32,
}

impl Default for CrossfeedEffect {
    fn default() -> Self {
        Self::new(PARAM_FCUT_HZ.default, PARAM_FEED_DB.default)
    }
}

impl CrossfeedEffect {
    /// Creates a BS2B crossfeed effect with cutoff `fcut_hz` and crossfeed level `feed_db`.
    pub fn new(fcut_hz: f32, feed_db: f32) -> Self {
        let mut fx = Self {
            fcut_hz: sanitize_param(
                fcut_hz,
                PARAM_FCUT_HZ.default,
                PARAM_FCUT_HZ.min,
                PARAM_FCUT_HZ.max,
            ),
            feed_db: sanitize_param(
                feed_db,
                PARAM_FEED_DB.default,
                PARAM_FEED_DB.min,
                PARAM_FEED_DB.max,
            ),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            lp_a: 0.0,
            lp_b: 0.0,
            feed_gain: 0.0,
            lp_l: 0.0,
            lp_r: 0.0,
        };
        fx.update_coeffs();
        fx
    }

    fn update_coeffs(&mut self) {
        let b = (-TAU * self.fcut_hz / self.sample_rate_hz).exp();
        self.lp_b = b;
        self.lp_a = 1.0 - b;
        let feed_lin = db_to_linear(-self.feed_db);
        self.feed_gain = feed_lin / (1.0 + feed_lin);
    }
}

impl AudioEffect for CrossfeedEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_coeffs();
    }

    fn reset(&mut self) {
        self.lp_l = 0.0;
        self.lp_r = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let a = self.lp_a;
        let b = self.lp_b;
        let k = self.feed_gain;
        let mut lp_l = self.lp_l;
        let mut lp_r = self.lp_r;
        let chans = buffer.channels_mut();

        if let Some((first, tail)) = chans.split_first_mut() {
            if let Some(second) = tail.first_mut() {
                for (l, r) in first.iter_mut().zip(second.iter_mut()) {
                    let xl = sanitize_sample(*l);
                    let xr = sanitize_sample(*r);
                    lp_l = a * xl + b * lp_l;
                    lp_r = a * xr + b * lp_r;
                    let diff = k * (lp_r - lp_l);
                    *l = xl + diff;
                    *r = xr - diff;
                }
                for extra in tail.iter_mut().skip(1) {
                    for sample in &mut **extra {
                        *sample = sanitize_sample(*sample);
                    }
                }
            } else {
                // Mono is preserved at unity gain while keeping both filters state-aligned.
                let mut lp = lp_l;
                for sample in &mut **first {
                    let x = sanitize_sample(*sample);
                    lp = a * x + b * lp;
                    *sample = x;
                }
                lp_l = lp;
                lp_r = lp;
            }
        }

        // Flush denormals once per block.
        self.lp_l = if lp_l.abs() < 1e-18 { 0.0 } else { lp_l };
        self.lp_r = if lp_r.abs() < 1e-18 { 0.0 } else { lp_r };
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "fcut_hz" => {
                self.fcut_hz = PARAM_FCUT_HZ.clamp(value);
                self.update_coeffs();
                true
            }
            "feed_db" => {
                self.feed_db = PARAM_FEED_DB.clamp(value);
                self.update_coeffs();
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "fcut_hz" => Some(self.fcut_hz),
            "feed_db" => Some(self.feed_db),
            _ => None,
        }
    }
}
