//! Lookahead brickwall output limiter implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    ParameterDescriptor, ParameterUnit, db_to_linear, exp_decay_coeff, linear_to_db,
    sanitize_sample, sanitize_sample_rate,
};

const LOOKAHEAD_MS: f32 = 2.0;

const PARAM_CEILING_DB: ParameterDescriptor = ParameterDescriptor {
    id: "ceiling_db",
    name: "Ceiling",
    min: -24.0,
    max: 0.0,
    default: -1.0,
    unit: ParameterUnit::Decibels,
};
const PARAM_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 1.0,
    max: 500.0,
    default: 50.0,
    unit: ParameterUnit::Milliseconds,
};

const PARAMETERS: &[ParameterDescriptor] = &[PARAM_CEILING_DB, PARAM_RELEASE_MS];

/// Static descriptor for [`LimiterEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "limiter",
    name: "Limiter",
    category: EffectCategory::Dynamics,
    parameters: PARAMETERS,
};

/// Fixed-capacity O(1) amortized sliding-window maximum deque (zero RT allocations).
#[derive(Debug, Clone, Default)]
struct SlidingWindowMax {
    /// Circular buffer of `(sample_index, peak_value)` pairs in strictly decreasing order.
    indices: Vec<u64>,
    values: Vec<f32>,
    head: usize,
    len: usize,
    window: u64,
    sample_counter: u64,
}

impl SlidingWindowMax {
    fn resize(&mut self, window: usize) {
        let cap = window.max(1);
        self.indices.resize(cap, 0);
        self.values.resize(cap, 0.0);
        self.window = u64::try_from(cap).unwrap_or(1);
        self.reset();
    }

    const fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.sample_counter = 0;
    }

    #[inline]
    fn push_and_max(&mut self, value: f32) -> f32 {
        let cap = self.values.len();
        if cap == 0 {
            return value;
        }
        let idx = self.sample_counter;
        self.sample_counter = self.sample_counter.wrapping_add(1);

        // Evict entries that have fallen outside the sliding window.
        while self.len > 0 {
            let front_idx = self.indices.get(self.head).copied().unwrap_or(0);
            if idx.wrapping_sub(front_idx) >= self.window {
                self.head = (self.head + 1) % cap;
                self.len -= 1;
            } else {
                break;
            }
        }

        // Maintain monotonically decreasing values from head to tail.
        while self.len > 0 {
            let back_pos = (self.head + self.len - 1) % cap;
            let back_val = self.values.get(back_pos).copied().unwrap_or(0.0);
            if back_val <= value {
                self.len -= 1;
            } else {
                break;
            }
        }

        let insert_pos = (self.head + self.len) % cap;
        if let Some(slot) = self.indices.get_mut(insert_pos) {
            *slot = idx;
        }
        if let Some(slot) = self.values.get_mut(insert_pos) {
            *slot = value;
        }
        if self.len < cap {
            self.len += 1;
        }

        self.values.get(self.head).copied().unwrap_or(value)
    }
}

/// Real-time safe stereo lookahead brickwall limiter with O(1) sliding-window peak detection,
/// smooth lookahead attack, smooth exponential release, and hard ceiling guard.
#[derive(Debug, Clone)]
pub struct LimiterEffect {
    ceiling_db: f32,
    ceiling_linear: f32,
    release_ms: f32,
    sample_rate_hz: f32,
    attack_coeff: f32,
    release_coeff: f32,
    delays: [Vec<f32>; klang_dsp::MAX_AUDIO_CHANNELS],
    peak_window: SlidingWindowMax,
    delay_pos: usize,
    gain: f32,
    last_gr_db: f32,
}

impl Default for LimiterEffect {
    fn default() -> Self {
        Self::new(PARAM_CEILING_DB.default, PARAM_RELEASE_MS.default)
    }
}

impl LimiterEffect {
    /// Creates a [`LimiterEffect`] with output `ceiling_db` (`[-24.0, 0.0]`) and `release_ms`.
    pub fn new(ceiling_db: f32, release_ms: f32) -> Self {
        let ceiling_db = PARAM_CEILING_DB.sanitize(ceiling_db);
        let release_ms = PARAM_RELEASE_MS.sanitize(release_ms);
        let mut limiter = Self {
            ceiling_db,
            ceiling_linear: db_to_linear(ceiling_db),
            release_ms,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            attack_coeff: 0.9,
            release_coeff: 0.999,
            delays: std::array::from_fn(|_| Vec::new()),
            peak_window: SlidingWindowMax::default(),
            delay_pos: 0,
            gain: 1.0,
            last_gr_db: 0.0,
        };
        limiter.prepare(DEFAULT_SAMPLE_RATE_F32, klang_dsp::DEFAULT_MAX_BLOCK_SIZE);
        limiter
    }

    fn update_coeffs(&mut self) {
        self.attack_coeff = exp_decay_coeff(LOOKAHEAD_MS * 0.25, self.sample_rate_hz);
        self.release_coeff = exp_decay_coeff(self.release_ms, self.sample_rate_hz);
    }
}

impl AudioEffect for LimiterEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.update_coeffs();
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "sample_rate_hz is bounded in [8_000, 384_000] so 2 ms lookahead <= 768 samples"
        )]
        let lookahead = ((LOOKAHEAD_MS * 0.001) * self.sample_rate_hz)
            .round()
            .max(1.0) as usize;
        for delay in &mut self.delays {
            delay.resize(lookahead, 0.0);
        }
        self.peak_window.resize(lookahead);
        self.reset();
    }

    fn reset(&mut self) {
        for delay in &mut self.delays {
            delay.fill(0.0);
        }
        self.peak_window.reset();
        self.delay_pos = 0;
        self.gain = 1.0;
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let delay_len = self.delays[0].len();
        let ceiling = self.ceiling_linear;
        let att = self.attack_coeff;
        let rel = self.release_coeff;
        let mut gain = self.gain;
        let mut min_gain = 1.0_f32;
        let mut pos = self.delay_pos;

        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        let ch_count = chans.len().min(klang_dsp::MAX_AUDIO_CHANNELS);

        for frame_idx in 0..frames {
            let mut in_peak = 0.0_f32;
            let mut delayed = [0.0_f32; klang_dsp::MAX_AUDIO_CHANNELS];
            let mut del_peak = 0.0_f32;

            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                let x = ch.get(frame_idx).copied().map_or(0.0, sanitize_sample);
                in_peak = in_peak.max(x.abs());
                let d = if delay_len > 0 {
                    let prev = self
                        .delays
                        .get(ch_idx)
                        .and_then(|v| v.get(pos))
                        .copied()
                        .unwrap_or(0.0);
                    if let Some(slot) = self.delays.get_mut(ch_idx).and_then(|v| v.get_mut(pos)) {
                        *slot = x;
                    }
                    prev
                } else {
                    x
                };
                if let Some(slot) = delayed.get_mut(ch_idx) {
                    *slot = d;
                }
                del_peak = del_peak.max(d.abs());
            }

            let window_peak = if delay_len > 0 {
                pos = (pos + 1) % delay_len;
                self.peak_window.push_and_max(in_peak).max(del_peak)
            } else {
                in_peak
            };

            let target_gain = if window_peak > ceiling && window_peak > 1e-12 {
                ceiling / window_peak
            } else {
                1.0
            };

            let coeff = if target_gain < gain { att } else { rel };
            gain = coeff * gain + (1.0 - coeff) * target_gain;
            if del_peak * gain > ceiling && del_peak > 1e-12 {
                gain = ceiling / del_peak;
            }

            if gain < min_gain {
                min_gain = gain;
            }

            for (ch_idx, ch) in chans.iter_mut().take(ch_count).enumerate() {
                let d = delayed.get(ch_idx).copied().unwrap_or(0.0);
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = (d * gain).clamp(-ceiling, ceiling);
                }
            }
        }

        self.delay_pos = pos;
        self.gain = gain;
        self.last_gr_db = linear_to_db(min_gain).min(0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "ceiling_db" => {
                self.ceiling_db = PARAM_CEILING_DB.clamp(value);
                self.ceiling_linear = db_to_linear(self.ceiling_db);
                true
            }
            "release_ms" => {
                self.release_ms = PARAM_RELEASE_MS.clamp(value);
                self.update_coeffs();
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "ceiling_db" => Some(self.ceiling_db),
            "release_ms" => Some(self.release_ms),
            _ => None,
        }
    }

    fn latency_samples(&self) -> usize {
        self.delays[0].len()
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}
