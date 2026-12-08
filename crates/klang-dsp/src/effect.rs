//! Core real-time [`AudioEffect`] trait implemented by all Klang DSP effects.

use std::fmt;

use crate::buffer::AudioBuffer;
use crate::descriptor::EffectDescriptor;

/// Real-time safe stereo audio effect interface.
///
/// Every built-in effect in `klang-effects` (and any future external plugin host wrapper)
/// implements this trait.
///
/// # Real-Time Safety Contract
/// Implementations of [`AudioEffect::process`] and [`AudioEffect::gain_reduction_db`] run
/// directly inside PipeWire `pw_filter` RT callbacks and **must never**:
/// - allocate or free heap memory
/// - acquire blocking locks (`Mutex`, `RwLock`)
/// - perform syscalls, file/network I/O, or logging
/// - panic (including unchecked indexing)
///
/// Any heap allocation or filter coefficient setup belongs in [`AudioEffect::prepare`].
pub trait AudioEffect: Send + fmt::Debug {
    /// Returns static metadata describing this effect and its parameters.
    fn descriptor(&self) -> &'static EffectDescriptor;

    /// Prepares internal buffers and filter states for `sample_rate_hz` and up to `max_block_size`
    /// frames per [`Self::process`] call. Called off the RT thread before audio starts.
    fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize);

    /// Clears internal delay lines, filter history, and envelopes without reallocating.
    fn reset(&mut self);

    /// Processes one stereo block in-place on the real-time audio thread.
    fn process(&mut self, buffer: &mut AudioBuffer<'_>);

    /// Updates a parameter by its descriptor `id` (RT-safe, zero allocations).
    ///
    /// Implementations should reject non-finite values and clamp finite values to the
    /// parameter's declared `[min, max]` range. Returns `true` if `id` matched a parameter
    /// and the value was accepted.
    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        let _ = (id, value);
        false
    }

    /// Reads the current value of a parameter by its descriptor `id`, or `None` if unknown.
    fn parameter(&self, id: &str) -> Option<f32> {
        let _ = id;
        None
    }

    /// Algorithmic lookahead / framing latency in samples (defaults to `0`).
    fn latency_samples(&self) -> usize {
        0
    }

    /// Current gain reduction in dB (`<= 0.0`, e.g. `-4.5`) for dynamics meters, or `0.0`.
    fn gain_reduction_db(&self) -> f32 {
        0.0
    }
}
