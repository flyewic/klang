//! Ordered real-time [`DspChain`] executing a sequence of [`AudioEffect`] slots.

use crate::buffer::AudioBuffer;
use crate::effect::AudioEffect;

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
#[derive(Debug, Default)]
pub struct DspChain {
    slots: Vec<EffectSlot>,
    bypass: BypassState,
    sample_rate_hz: f32,
    max_block_size: usize,
}

impl DspChain {
    /// Creates an empty [`DspChain`] configured for `sample_rate_hz` and `max_block_size`.
    pub fn new(sample_rate_hz: f32, max_block_size: usize) -> Self {
        Self {
            slots: Vec::new(),
            bypass: BypassState::Active,
            sample_rate_hz: sample_rate_hz.max(8_000.0),
            max_block_size: max_block_size.max(1),
        }
    }

    /// Appends a prepared [`EffectSlot`] to the end of the chain.
    pub fn push(&mut self, id: impl Into<String>, mut effect: Box<dyn AudioEffect>) {
        effect.prepare(self.sample_rate_hz, self.max_block_size);
        self.slots.push(EffectSlot {
            id: id.into(),
            bypass: BypassState::Active,
            effect,
        });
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

    /// Prepares all slots for a new sample rate or maximum block size (off-RT).
    pub fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize) {
        self.sample_rate_hz = sample_rate_hz.max(8_000.0);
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
