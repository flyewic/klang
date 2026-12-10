//! Static metadata descriptors for audio effects and their parameters.
//!
//! Every [`crate::AudioEffect`] exposes an [`EffectDescriptor`] so CLI, GUI,
//! and schema introspection can discover and validate parameters uniformly.

/// Functional grouping of an audio effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectCategory {
    /// Equalization and tonal shaping (Parametric EQ, shelving, filters).
    Eq,
    /// Dynamic range processing (Noise Gate, Compressor, Limiter, De-Esser).
    Dynamics,
    /// Speech enhancement and noise removal (RNNoise, DeepFilterNet).
    Restoration,
    /// Utility and routing helpers (Gain, Polarity, Stereo tools).
    Utility,
    /// Spatial and time-based effects (Reverb, Delay, Crossfeed).
    Spatial,
}

/// Physical unit displayed for a parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParameterUnit {
    /// Decibels (`dB`).
    Decibels,
    /// Frequency in Hertz (`Hz`).
    Hertz,
    /// Time in milliseconds (`ms`).
    Milliseconds,
    /// Compression/expansion ratio (`:1`).
    Ratio,
    /// Normalized percentage (`0.0..=1.0`).
    Percent,
    /// Dimensionless factor (e.g. filter `Q`).
    Unitless,
}

/// Static schema for a single controllable parameter of an [`crate::AudioEffect`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParameterDescriptor {
    /// Stable snake_case parameter key (e.g. `"threshold_db"`, `"mix"`).
    pub id: &'static str,
    /// Human-readable display name.
    pub name: &'static str,
    /// Minimum allowed value.
    pub min: f32,
    /// Maximum allowed value.
    pub max: f32,
    /// Default value.
    pub default: f32,
    /// Display unit.
    pub unit: ParameterUnit,
}

impl ParameterDescriptor {
    /// Clamps a finite parameter `value` to `[self.min, self.max]`.
    #[inline]
    pub const fn clamp(&self, value: f32) -> f32 {
        value.clamp(self.min, self.max)
    }

    /// Clamps a finite parameter `value` to `[self.min, self.max]`, falling back to
    /// `self.default` if `value` is non-finite.
    #[inline]
    pub fn sanitize(&self, value: f32) -> f32 {
        crate::sanitize_param(value, self.default, self.min, self.max)
    }
}

/// Static descriptor identifying an [`crate::AudioEffect`] implementation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectDescriptor {
    /// Stable snake_case effect type ID (e.g. `"parametric_eq"`, `"noise_suppression"`).
    pub id: &'static str,
    /// Human-readable effect name (e.g. `"Parametric EQ"`).
    pub name: &'static str,
    /// Functional category.
    pub category: EffectCategory,
    /// Ordered list of controllable parameters.
    pub parameters: &'static [ParameterDescriptor],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_descriptor_clamp_and_sanitize() {
        const PARAM: ParameterDescriptor = ParameterDescriptor {
            id: "gain_db",
            name: "Gain",
            min: -60.0,
            max: 18.0,
            default: 0.0,
            unit: ParameterUnit::Decibels,
        };
        assert_eq!(PARAM.clamp(-100.0), -60.0);
        assert_eq!(PARAM.clamp(30.0), 18.0);
        assert_eq!(PARAM.clamp(3.0), 3.0);
        assert_eq!(PARAM.sanitize(f32::NAN), 0.0);
        assert_eq!(PARAM.sanitize(f32::INFINITY), 0.0);
        assert_eq!(PARAM.sanitize(50.0), 18.0);
    }
}
