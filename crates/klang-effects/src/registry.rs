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
            not(feature = "gain"),
            expect(unused_mut, reason = "no built-in effect features enabled")
        )]
        let mut registry = Self::new();
        #[cfg(feature = "gain")]
        registry.register(&crate::gain::DESCRIPTOR, || {
            Box::new(crate::gain::GainEffect::default())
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
