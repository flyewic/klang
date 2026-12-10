//! Real-time safe stereo utility effect (Mid/Side width, L/R channel swap, phase invert).

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    OnePoleSmoother, ParameterDescriptor, ParameterUnit, sanitize_param, sanitize_sample,
    sanitize_sample_rate,
};

const PARAM_WIDTH: ParameterDescriptor = ParameterDescriptor {
    id: "width",
    name: "Stereo Width",
    min: 0.0,
    max: 2.0,
    default: 1.0,
    unit: ParameterUnit::Ratio,
};

const PARAM_SWAP_CHANNELS: ParameterDescriptor = ParameterDescriptor {
    id: "swap_channels",
    name: "Swap L/R",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

const PARAM_INVERT_LEFT: ParameterDescriptor = ParameterDescriptor {
    id: "invert_left",
    name: "Invert Left",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

const PARAM_INVERT_RIGHT: ParameterDescriptor = ParameterDescriptor {
    id: "invert_right",
    name: "Invert Right",
    min: 0.0,
    max: 1.0,
    default: 0.0,
    unit: ParameterUnit::Unitless,
};

const PARAMS: &[ParameterDescriptor] = &[
    PARAM_WIDTH,
    PARAM_SWAP_CHANNELS,
    PARAM_INVERT_LEFT,
    PARAM_INVERT_RIGHT,
];

/// Static descriptor for the built-in stereo tools effect.
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "stereo_tools",
    name: "Stereo Tools",
    category: EffectCategory::Utility,
    parameters: PARAMS,
};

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

        for (l, r) in buffer.iter_frames_mut() {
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
