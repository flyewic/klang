//! Static metadata descriptors for audio effects and their parameters.
//!
//! Every [`crate::AudioEffect`] exposes an [`EffectDescriptor`] so CLI, MCP, GUI,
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
