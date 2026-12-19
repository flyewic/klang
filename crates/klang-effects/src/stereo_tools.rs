//! Real-time safe stereo utility effect (Mid/Side width, L/R channel swap, phase invert).

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectDescriptor, OnePoleSmoother,
    ParameterDescriptor, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAM_WIDTH: ParameterDescriptor = klang_dsp::builtin::STEREO_TOOLS_WIDTH;

/// Static descriptor for the built-in stereo tools effect.
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::STEREO_TOOLS_DESCRIPTOR;

/// Real-time safe stereo width, channel swap, and polarity inversion processor.
#[derive(Debug, Clone)]
pub struct StereoToolsEffect {
    width: f32,
    swap_channels: bool,
    invert_left: bool,
    invert_right: bool,
    width_smoother: OnePoleSmoother,
}

impl Default for StereoToolsEffect {
    fn default() -> Self {
        Self::new(PARAM_WIDTH.default, false, false, false)
    }
}

impl StereoToolsEffect {
    /// Creates a stereo tools effect with the given M/S width and channel polarity/swap flags.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "mirrors the three independent stereo toggle parameters"
    )]
    pub fn new(width: f32, swap_channels: bool, invert_left: bool, invert_right: bool) -> Self {
        let width = sanitize_param(width, PARAM_WIDTH.default, PARAM_WIDTH.min, PARAM_WIDTH.max);
        let mut width_smoother = OnePoleSmoother::new(width, 5.0);
        width_smoother.prepare(DEFAULT_SAMPLE_RATE_F32);
        Self {
            width,
            swap_channels,
            invert_left,
            invert_right,
            width_smoother,
        }
    }
}

impl AudioEffect for StereoToolsEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.width_smoother
            .prepare(sanitize_sample_rate(sample_rate_hz));
    }

    fn reset(&mut self) {
        self.width_smoother.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let inv_l = if self.invert_left { -1.0_f32 } else { 1.0_f32 };
        let inv_r = if self.invert_right { -1.0_f32 } else { 1.0_f32 };
        let chans = buffer.channels_mut();

        if let Some((first, tail)) = chans.split_first_mut() {
            if let Some(second) = tail.first_mut() {
                for (l, r) in first.iter_mut().zip(second.iter_mut()) {
                    let (mut xl, mut xr) = (sanitize_sample(*l), sanitize_sample(*r));
                    if self.swap_channels {
                        std::mem::swap(&mut xl, &mut xr);
                    }
                    xl *= inv_l;
                    xr *= inv_r;

                    let w = self.width_smoother.next_sample();
                    let mid = f32::midpoint(xl, xr);
                    let side = 0.5 * (xl - xr) * w;
                    *l = mid + side;
                    *r = mid - side;
                }
                for extra in tail.iter_mut().skip(1) {
                    for sample in &mut **extra {
                        *sample = sanitize_sample(*sample);
                    }
                }
            } else {
                // Mono has no stereo width; apply the left polarity flag to channel 0.
                for sample in &mut **first {
                    self.width_smoother.next_sample();
                    let x = sanitize_sample(*sample);
                    *sample = x * inv_l;
                }
            }
        }
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "width" => {
                self.width = PARAM_WIDTH.clamp(value);
                self.width_smoother.set_target(self.width);
                true
            }
            "swap_channels" => {
                self.swap_channels = value >= 0.5;
                true
            }
            "invert_left" => {
                self.invert_left = value >= 0.5;
                true
            }
            "invert_right" => {
                self.invert_right = value >= 0.5;
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "width" => Some(self.width),
            "swap_channels" => Some(if self.swap_channels { 1.0 } else { 0.0 }),
            "invert_left" => Some(if self.invert_left { 1.0 } else { 0.0 }),
            "invert_right" => Some(if self.invert_right { 1.0 } else { 0.0 }),
            _ => None,
        }
    }
}
