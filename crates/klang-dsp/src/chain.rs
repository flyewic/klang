//! Ordered real-time [`DspChain`] executing a sequence of [`AudioEffect`] slots.

use std::fmt;

use crate::buffer::AudioBuffer;
use crate::effect::AudioEffect;

/// Errors returned when mutating a [`DspChain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainError {
    /// A slot with the given identifier already exists in the chain.
    DuplicateSlotId(String),
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateSlotId(id) => write!(f, "duplicate DSP slot id: {id}"),
        }
    }
}

impl std::error::Error for ChainError {}

/// Bypass mode for an individual slot or an entire [`DspChain`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BypassState {
    /// Effect is active and processes audio.
    #[default]
    Active,
    /// Effect is bypassed (audio passes through untouched).
    Bypassed,
}

/// One slot in a [`DspChain`].
#[derive(Debug)]
pub struct EffectSlot {
    /// Stable slot identifier within the chain.
    pub id: String,
    /// Active or bypassed state.
    pub bypass: BypassState,
    /// Concrete boxed [`AudioEffect`] implementation.
    pub effect: Box<dyn AudioEffect>,
}

/// Ordered sequence of [`EffectSlot`]s attached to a single audio strip or virtual node.
#[derive(Debug)]
pub struct DspChain {
    slots: Vec<EffectSlot>,
    bypass: BypassState,
    sample_rate_hz: f32,
    max_block_size: usize,
}

impl Default for DspChain {
    fn default() -> Self {
        Self::new(
            crate::DEFAULT_SAMPLE_RATE_F32,
            crate::DEFAULT_MAX_BLOCK_SIZE,
        )
    }
}

impl DspChain {
    /// Creates an empty [`DspChain`] configured for `sample_rate_hz` and `max_block_size`.
    pub fn new(sample_rate_hz: f32, max_block_size: usize) -> Self {
        Self {
            slots: Vec::new(),
            bypass: BypassState::Active,
            sample_rate_hz: crate::sanitize_sample_rate(sample_rate_hz),
            max_block_size: max_block_size.max(1),
        }
    }

    /// Appends a prepared [`EffectSlot`] to the end of the chain.
    ///
    /// # Errors
    /// Returns [`ChainError::DuplicateSlotId`] if a slot with the same `id` already exists.
    pub fn push(
        &mut self,
        id: impl Into<String>,
        mut effect: Box<dyn AudioEffect>,
    ) -> Result<(), ChainError> {
        let id = id.into();
        if self.slots.iter().any(|s| s.id == id) {
            return Err(ChainError::DuplicateSlotId(id));
        }
        effect.prepare(self.sample_rate_hz, self.max_block_size);
        self.slots.push(EffectSlot {
            id,
            bypass: BypassState::Active,
            effect,
        });
        Ok(())
    }

    /// Returns the number of slots in this chain.
    pub const fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` when the chain has no effect slots.
    pub const fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Sets the chain-wide bypass state.
    pub const fn set_bypass(&mut self, bypass: BypassState) {
        self.bypass = bypass;
    }

    /// Returns the chain-wide bypass state.
    pub const fn bypass(&self) -> BypassState {
        self.bypass
    }

    /// Sets the bypass state of a single slot by `slot_id`. Returns `true` if found.
    pub fn set_slot_bypass(&mut self, slot_id: &str, bypass: BypassState) -> bool {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.id == slot_id) {
            slot.bypass = bypass;
            true
        } else {
            false
        }
    }

    /// Sets the bypass state of a slot by positional index (RT-safe, zero allocations).
    pub fn set_slot_bypass_by_index(&mut self, slot_index: usize, bypass: BypassState) -> bool {
        if let Some(slot) = self.slots.get_mut(slot_index) {
            slot.bypass = bypass;
            true
        } else {
            false
        }
    }

    /// Replaces the [`AudioEffect`] inside the slot at `slot_index` without touching sibling
    /// slots (RT-safe, zero allocations).
    ///
    /// Returns `Ok(old_effect)` on success so the caller can return the old effect off-RT for
    /// dropping, or `Err(effect)` if `slot_index` is out of bounds.
    ///
    /// # Errors
    /// Returns `Err(effect)` when `slot_index >= self.len()`.
    pub fn replace_slot_effect(
        &mut self,
        slot_index: usize,
        effect: Box<dyn AudioEffect>,
    ) -> Result<Box<dyn AudioEffect>, Box<dyn AudioEffect>> {
        if let Some(slot) = self.slots.get_mut(slot_index) {
            Ok(std::mem::replace(&mut slot.effect, effect))
        } else {
            Err(effect)
        }
    }

    /// Updates a parameter on the slot identified by `slot_id` (RT-safe, zero allocations).
    ///
    /// Returns `true` if the slot was found and the effect accepted the parameter update.
    pub fn set_slot_parameter(&mut self, slot_id: &str, param_id: &str, value: f32) -> bool {
        self.slots
            .iter_mut()
            .find(|s| s.id == slot_id)
            .is_some_and(|slot| slot.effect.set_parameter(param_id, value))
    }

    /// Updates a parameter on the slot at `slot_index` (RT-safe, zero allocations).
    pub fn set_slot_parameter_by_index(
        &mut self,
        slot_index: usize,
        param_id: &str,
        value: f32,
    ) -> bool {
        self.slots
            .get_mut(slot_index)
            .is_some_and(|slot| slot.effect.set_parameter(param_id, value))
    }

    /// Reads a parameter value from the slot identified by `slot_id`, or `None` if either
    /// the slot or parameter is unknown.
    pub fn slot_parameter(&self, slot_id: &str, param_id: &str) -> Option<f32> {
        self.slots
            .iter()
            .find(|s| s.id == slot_id)
            .and_then(|slot| slot.effect.parameter(param_id))
    }

    /// Prepares all slots for a new sample rate or maximum block size (off-RT).
    pub fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize) {
        self.sample_rate_hz = crate::sanitize_sample_rate(sample_rate_hz);
        self.max_block_size = max_block_size.max(1);
        for slot in &mut self.slots {
            slot.effect
                .prepare(self.sample_rate_hz, self.max_block_size);
        }
    }

    /// Resets all effect states without reallocating.
    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.effect.reset();
        }
    }

    /// Total algorithmic latency across all active slots in samples.
    pub fn total_latency_samples(&self) -> usize {
        if self.bypass == BypassState::Bypassed {
            return 0;
        }
        self.slots
            .iter()
            .filter(|s| s.bypass == BypassState::Active)
            .map(|s| s.effect.latency_samples())
            .sum()
    }

    /// Returns the most negative gain reduction (in dB, `<= 0.0`) across all active slots.
    pub fn gain_reduction_db(&self) -> f32 {
        if self.bypass == BypassState::Bypassed {
            return 0.0;
        }
        self.slots
            .iter()
            .filter(|s| s.bypass == BypassState::Active)
            .map(|s| s.effect.gain_reduction_db())
            .fold(0.0_f32, f32::min)
    }

    /// Returns a read-only slice of all slots in the chain.
    pub fn slots(&self) -> &[EffectSlot] {
        &self.slots
    }

    /// Processes `buffer` through every active slot in order (RT-safe, zero allocations).
    pub fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if self.bypass == BypassState::Bypassed || buffer.is_empty() {
            return;
        }
        for slot in &mut self.slots {
            if slot.bypass == BypassState::Active {
                slot.effect.process(buffer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crate::descriptor::{EffectCategory, EffectDescriptor};

    use super::*;

    const MOCK_DESC: EffectDescriptor = EffectDescriptor {
        id: "mock",
        name: "Mock",
        category: EffectCategory::Utility,
        parameters: &[],
    };

    #[derive(Debug)]
    struct RecordingEffect {
        prepared: Arc<Mutex<Option<(f32, usize)>>>,
    }

    impl AudioEffect for RecordingEffect {
        fn descriptor(&self) -> &'static EffectDescriptor {
            &MOCK_DESC
        }

        fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize) {
            if let Ok(mut guard) = self.prepared.lock() {
                *guard = Some((sample_rate_hz, max_block_size));
            }
        }

        fn reset(&mut self) {}

        fn process(&mut self, _buffer: &mut AudioBuffer<'_>) {}
    }

    #[test]
    fn default_chain_prepares_with_valid_defaults() {
        let prepared = Arc::new(Mutex::new(None));
        let mut chain = DspChain::default();
        chain
            .push(
                "slot-1",
                Box::new(RecordingEffect {
                    prepared: Arc::clone(&prepared),
                }),
            )
            .expect("unique slot id");

        assert_eq!(
            *prepared.lock().expect("lock"),
            Some((48_000.0, crate::DEFAULT_MAX_BLOCK_SIZE))
        );
    }

    #[test]
    fn push_rejects_duplicate_slot_ids() {
        let mut chain = DspChain::default();
        let make = || {
            Box::new(RecordingEffect {
                prepared: Arc::new(Mutex::new(None)),
            })
        };
        assert_eq!(chain.push("eq", make()), Ok(()));
        assert_eq!(
            chain.push("eq", make()),
            Err(ChainError::DuplicateSlotId("eq".to_owned()))
        );
        assert_eq!(chain.len(), 1);
    }
}
