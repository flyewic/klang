//! Registry for discovering and instantiating [`AudioEffect`] implementations by ID.

use std::collections::BTreeMap;
use std::fmt;

use klang_dsp::{AudioEffect, EffectDescriptor};

/// Constructor callback producing a boxed default instance of an [`AudioEffect`].
pub type EffectConstructor = fn() -> Box<dyn AudioEffect>;

struct RegisteredEffect {
    descriptor: &'static EffectDescriptor,
    constructor: EffectConstructor,
}

impl fmt::Debug for RegisteredEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisteredEffect")
            .field("id", &self.descriptor.id)
            .finish_non_exhaustive()
    }
}

/// Catalog of available audio effects that `klang-engine` can instantiate and introspect.
#[derive(Debug, Default)]
pub struct EffectRegistry {
    effects: BTreeMap<&'static str, RegisteredEffect>,
}

impl EffectRegistry {
    /// Creates an empty [`EffectRegistry`].
    pub const fn new() -> Self {
        Self {
            effects: BTreeMap::new(),
        }
    }

    /// Builds a registry pre-populated with all enabled built-in Klang effects.
    pub fn with_builtins() -> Self {
        #[cfg_attr(
            not(any(
                feature = "gain",
                feature = "parametric-eq",
                feature = "noise-suppression",
                feature = "noise-gate",
                feature = "compressor",
                feature = "limiter",
                feature = "de-esser",
                feature = "crossfeed",
                feature = "stereo-tools",
                feature = "signal-generator",
                feature = "loudness",
                feature = "multiband-compressor",
                feature = "convolver",
                feature = "sidechain-ducker",
                feature = "crossover",
            )),
            expect(unused_mut, reason = "no built-in effect features enabled")
        )]
        let mut registry = Self::new();
        #[cfg(feature = "gain")]
        registry.register(&crate::gain::DESCRIPTOR, || {
            Box::new(crate::gain::GainEffect::default())
        });
        #[cfg(feature = "parametric-eq")]
        registry.register(&crate::parametric_eq::DESCRIPTOR, || {
            Box::new(crate::parametric_eq::ParametricEqEffect::default())
        });
        #[cfg(feature = "noise-suppression")]
        registry.register(&crate::noise_suppression::DESCRIPTOR, || {
            Box::new(crate::noise_suppression::NoiseSuppressionEffect::default())
        });
        #[cfg(feature = "noise-gate")]
        registry.register(&crate::noise_gate::DESCRIPTOR, || {
            Box::new(crate::noise_gate::NoiseGateEffect::default())
        });
        #[cfg(feature = "compressor")]
        registry.register(&crate::compressor::DESCRIPTOR, || {
            Box::new(crate::compressor::CompressorEffect::default())
        });
        #[cfg(feature = "limiter")]
        registry.register(&crate::limiter::DESCRIPTOR, || {
            Box::new(crate::limiter::LimiterEffect::default())
        });
        #[cfg(feature = "de-esser")]
        registry.register(&crate::de_esser::DESCRIPTOR, || {
            Box::new(crate::de_esser::DeEsserEffect::default())
        });
        #[cfg(feature = "crossfeed")]
        registry.register(&crate::crossfeed::DESCRIPTOR, || {
            Box::new(crate::crossfeed::CrossfeedEffect::default())
        });
        #[cfg(feature = "stereo-tools")]
        registry.register(&crate::stereo_tools::DESCRIPTOR, || {
            Box::new(crate::stereo_tools::StereoToolsEffect::default())
        });
        #[cfg(feature = "signal-generator")]
        registry.register(&crate::signal_generator::DESCRIPTOR, || {
            Box::new(crate::signal_generator::SignalGeneratorEffect::default())
        });
        #[cfg(feature = "loudness")]
        registry.register(&crate::loudness::DESCRIPTOR, || {
            Box::new(crate::loudness::LoudnessEffect::default())
        });
        #[cfg(feature = "multiband-compressor")]
        registry.register(&crate::multiband_compressor::DESCRIPTOR, || {
            Box::new(crate::multiband_compressor::MultibandCompressorEffect::default())
        });
        #[cfg(feature = "convolver")]
        registry.register(&crate::convolver::DESCRIPTOR, || {
            Box::new(crate::convolver::ConvolverEffect::default())
        });
        #[cfg(feature = "sidechain-ducker")]
        registry.register(&crate::sidechain_ducker::DESCRIPTOR, || {
            Box::new(crate::sidechain_ducker::SidechainDuckerEffect::default())
        });
        #[cfg(feature = "crossover")]
        registry.register(&crate::crossover::DESCRIPTOR, || {
            Box::new(crate::crossover::CrossoverEffect::default())
        });
        registry
    }

    /// Registers an effect constructor under `descriptor.id`.
    pub fn register(
        &mut self,
        descriptor: &'static EffectDescriptor,
        constructor: EffectConstructor,
    ) {
        self.effects.insert(
            descriptor.id,
            RegisteredEffect {
                descriptor,
                constructor,
            },
        );
    }

    /// Returns descriptors for all registered effects in deterministic ID order.
    pub fn descriptors(&self) -> Vec<&'static EffectDescriptor> {
        self.effects.values().map(|e| e.descriptor).collect()
    }

    /// Looks up a registered effect descriptor by its stable ID.
    pub fn descriptor(&self, id: &str) -> Option<&'static EffectDescriptor> {
        self.effects.get(id).map(|e| e.descriptor)
    }

    /// Instantiates a fresh default [`AudioEffect`] for `id`, or `None` if unknown.
    pub fn create(&self, id: &str) -> Option<Box<dyn AudioEffect>> {
        self.effects.get(id).map(|entry| (entry.constructor)())
    }
}
