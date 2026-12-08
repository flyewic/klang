//! Built-in real-time safe audio effects implementing [`klang_dsp::AudioEffect`].
//!
//! Each effect lives in its own module behind a Cargo feature flag and registers itself
//! in [`EffectRegistry::with_builtins`].

#[cfg(feature = "compressor")]
pub mod compressor;
#[cfg(feature = "de-esser")]
pub mod de_esser;
#[cfg(feature = "gain")]
pub mod gain;
#[cfg(feature = "limiter")]
pub mod limiter;
#[cfg(feature = "noise-gate")]
pub mod noise_gate;
#[cfg(feature = "noise-suppression")]
pub mod noise_suppression;
#[cfg(feature = "parametric-eq")]
pub mod parametric_eq;
mod registry;

#[cfg(feature = "compressor")]
pub use compressor::CompressorEffect;
#[cfg(feature = "de-esser")]
pub use de_esser::DeEsserEffect;
#[cfg(feature = "gain")]
pub use gain::GainEffect;
#[cfg(feature = "limiter")]
pub use limiter::LimiterEffect;
#[cfg(feature = "noise-gate")]
pub use noise_gate::NoiseGateEffect;
#[cfg(feature = "noise-suppression")]
pub use noise_suppression::NoiseSuppressionEffect;
#[cfg(feature = "parametric-eq")]
pub use parametric_eq::{EqBandConfig, MAX_EQ_BANDS, ParametricEqEffect};
pub use registry::{EffectConstructor, EffectRegistry};
