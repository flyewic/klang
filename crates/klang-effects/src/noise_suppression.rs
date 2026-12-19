//! Speech noise suppression (RNNoise via `nnnoiseless`) implementing [`AudioEffect`].

use std::fmt;

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectDescriptor, ParameterDescriptor,
    sanitize_sample, sanitize_sample_rate,
};
use nnnoiseless::{DenoiseState, FRAME_SIZE};

const PARAM_VAD_THRESHOLD: ParameterDescriptor =
    klang_dsp::builtin::NOISE_SUPPRESSION_VAD_THRESHOLD;
const PARAM_MIX: ParameterDescriptor = klang_dsp::builtin::NOISE_SUPPRESSION_MIX;

/// Static descriptor for [`NoiseSuppressionEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::NOISE_SUPPRESSION_DESCRIPTOR;

const RNNOISE_SAMPLE_RATE_HZ: f32 = 48_000.0;
const RNNOISE_SCALE: f32 = 32_768.0;
const INV_RNNOISE_SCALE: f32 = 1.0 / RNNOISE_SCALE;
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "FRAME_SIZE (480) is exact in f32"
)]
const INV_FRAME_SIZE: f32 = 1.0 / (FRAME_SIZE as f32);

/// Real-time safe stereo RNNoise speech denoiser with time-aligned wet/dry mixing and
/// smooth per-sample VAD gain ramping.
///
/// RNNoise operates natively at 48 kHz; at other sample rates this effect passes audio
/// through cleanly without mangling pitch or VAD. Total algorithmic latency at 48 kHz is
/// `2 * FRAME_SIZE` (960 samples = 20 ms).
pub struct NoiseSuppressionEffect {
    vad_threshold: f32,
    mix: f32,
    sample_rate_hz: f32,
    rate_supported: bool,
    state_l: Box<DenoiseState<'static>>,
    state_r: Box<DenoiseState<'static>>,
    in_l: [f32; FRAME_SIZE],
    in_r: [f32; FRAME_SIZE],
    proc_l: [f32; FRAME_SIZE],
    proc_r: [f32; FRAME_SIZE],
    out_l: [f32; FRAME_SIZE],
    out_r: [f32; FRAME_SIZE],
    dry_l: [f32; FRAME_SIZE],
    dry_r: [f32; FRAME_SIZE],
    prev_dry_l: [f32; FRAME_SIZE],
    prev_dry_r: [f32; FRAME_SIZE],
    pos: usize,
    vad_gain: f32,
}

impl fmt::Debug for NoiseSuppressionEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoiseSuppressionEffect")
            .field("vad_threshold", &self.vad_threshold)
            .field("mix", &self.mix)
            .field("rate_supported", &self.rate_supported)
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl Default for NoiseSuppressionEffect {
    fn default() -> Self {
        Self::new(PARAM_VAD_THRESHOLD.default, PARAM_MIX.default)
    }
}

impl NoiseSuppressionEffect {
    /// Creates a [`NoiseSuppressionEffect`] with `vad_threshold` and wet/dry `mix` in `[0.0, 1.0]`.
    pub fn new(vad_threshold: f32, mix: f32) -> Self {
        Self {
            vad_threshold: PARAM_VAD_THRESHOLD.sanitize(vad_threshold),
            mix: PARAM_MIX.sanitize(mix),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            rate_supported: true,
            state_l: DenoiseState::new(),
            state_r: DenoiseState::new(),
            in_l: [0.0; FRAME_SIZE],
            in_r: [0.0; FRAME_SIZE],
            proc_l: [0.0; FRAME_SIZE],
            proc_r: [0.0; FRAME_SIZE],
            out_l: [0.0; FRAME_SIZE],
            out_r: [0.0; FRAME_SIZE],
            dry_l: [0.0; FRAME_SIZE],
            dry_r: [0.0; FRAME_SIZE],
            prev_dry_l: [0.0; FRAME_SIZE],
            prev_dry_r: [0.0; FRAME_SIZE],
            pos: 0,
            vad_gain: 1.0,
        }
    }

    fn process_frame(&mut self) {
        let vad_l = self.state_l.process_frame(&mut self.proc_l, &self.in_l);
        let vad_r = self.state_r.process_frame(&mut self.proc_r, &self.in_r);
        let vad = vad_l.max(vad_r);

        let target_gate = if self.vad_threshold <= 0.0 || vad >= self.vad_threshold {
            1.0
        } else {
            0.0
        };
        let start_gain = self.vad_gain;
        let end_gain = start_gain + (target_gate - start_gain) * 0.35;
        let gain_step = (end_gain - start_gain) * INV_FRAME_SIZE;
        self.vad_gain = end_gain;

        let wet = self.mix;
        let dry = 1.0 - wet;
        let mut cur_gain = start_gain;

        for ((((ol, or), (&pl, &pr)), &dl), &dr) in self
            .out_l
            .iter_mut()
            .zip(self.out_r.iter_mut())
            .zip(self.proc_l.iter().zip(self.proc_r.iter()))
            .zip(self.prev_dry_l.iter())
            .zip(self.prev_dry_r.iter())
        {
            let denoised_l = pl * INV_RNNOISE_SCALE * cur_gain;
            let denoised_r = pr * INV_RNNOISE_SCALE * cur_gain;
            *ol = dl * dry + denoised_l * wet;
            *or = dr * dry + denoised_r * wet;
            cur_gain += gain_step;
        }

        std::mem::swap(&mut self.prev_dry_l, &mut self.dry_l);
        std::mem::swap(&mut self.prev_dry_r, &mut self.dry_r);
    }
}

impl AudioEffect for NoiseSuppressionEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.rate_supported = (self.sample_rate_hz - RNNOISE_SAMPLE_RATE_HZ).abs() < 1.0;
        self.state_l = DenoiseState::new();
        self.state_r = DenoiseState::new();
        self.clear_buffers();
    }

    fn reset(&mut self) {
        self.clear_buffers();
        // Flush RNNoise's internal STFT overlap-add buffers without allocating.
        let zeros = [0.0_f32; FRAME_SIZE];
        for _ in 0..2 {
            self.state_l.process_frame(&mut self.proc_l, &zeros);
            self.state_r.process_frame(&mut self.proc_r, &zeros);
        }
        self.proc_l.fill(0.0);
        self.proc_r.fill(0.0);
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        if !self.rate_supported {
            for channel in buffer.channels_mut() {
                for sample in &mut **channel {
                    *sample = sanitize_sample(*sample);
                }
            }
            return;
        }
        let chans = buffer.channels_mut();
        if let Some((first, tail)) = chans.split_first_mut() {
            if let Some(second) = tail.first_mut() {
                for (left, right) in first.iter_mut().zip(second.iter_mut()) {
                    self.process_pair_frame(left, right);
                }
                for extra in tail.iter_mut().skip(1) {
                    for sample in &mut **extra {
                        *sample = sanitize_sample(*sample);
                    }
                }
            } else {
                for sample in &mut **first {
                    self.process_mono_frame(sample);
                }
            }
        }
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "vad_threshold" => {
                self.vad_threshold = PARAM_VAD_THRESHOLD.clamp(value);
                true
            }
            "mix" => {
                self.mix = PARAM_MIX.clamp(value);
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "vad_threshold" => Some(self.vad_threshold),
            "mix" => Some(self.mix),
            _ => None,
        }
    }

    fn latency_samples(&self) -> usize {
        if self.rate_supported {
            2 * FRAME_SIZE
        } else {
            0
        }
    }
}

impl NoiseSuppressionEffect {
    fn process_pair_frame(&mut self, left: &mut f32, right: &mut f32) {
        let l = sanitize_sample(*left);
        let r = sanitize_sample(*right);
        let idx = self.pos;

        let out_l = self.out_l.get(idx).copied().unwrap_or(0.0);
        let out_r = self.out_r.get(idx).copied().unwrap_or(0.0);

        if let Some(slot) = self.in_l.get_mut(idx) {
            *slot = l * RNNOISE_SCALE;
        }
        if let Some(slot) = self.in_r.get_mut(idx) {
            *slot = r * RNNOISE_SCALE;
        }
        if let Some(slot) = self.dry_l.get_mut(idx) {
            *slot = l;
        }
        if let Some(slot) = self.dry_r.get_mut(idx) {
            *slot = r;
        }

        *left = out_l;
        *right = out_r;
        self.advance_frame_pos();
    }

    fn process_mono_frame(&mut self, sample: &mut f32) {
        let x = sanitize_sample(*sample);
        let idx = self.pos;
        let out_l = self.out_l.get(idx).copied().unwrap_or(0.0);
        if let Some(slot) = self.in_l.get_mut(idx) {
            *slot = x * RNNOISE_SCALE;
        }
        if let Some(slot) = self.in_r.get_mut(idx) {
            *slot = x * RNNOISE_SCALE;
        }
        if let Some(slot) = self.dry_l.get_mut(idx) {
            *slot = x;
        }
        if let Some(slot) = self.dry_r.get_mut(idx) {
            *slot = x;
        }
        *sample = out_l;
        self.advance_frame_pos();
    }

    fn advance_frame_pos(&mut self) {
        self.pos += 1;
        if self.pos >= FRAME_SIZE {
            self.pos = 0;
            self.process_frame();
        }
    }

    fn clear_buffers(&mut self) {
        self.in_l.fill(0.0);
        self.in_r.fill(0.0);
        self.proc_l.fill(0.0);
        self.proc_r.fill(0.0);
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        self.dry_l.fill(0.0);
        self.dry_r.fill(0.0);
        self.prev_dry_l.fill(0.0);
        self.prev_dry_r.fill(0.0);
        self.pos = 0;
        self.vad_gain = 1.0;
    }
}
