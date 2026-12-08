//! Non-allocating stereo planar audio buffer passed into real-time [`crate::AudioEffect::process`] calls.

/// Mutable stereo planar audio block (`left` and `right` slices of equal length).
///
/// Designed for PipeWire `pw_filter` callbacks: zero heap allocations, zero copies.
#[derive(Debug)]
pub struct AudioBuffer<'a> {
    left: &'a mut [f32],
    right: &'a mut [f32],
}

impl<'a> AudioBuffer<'a> {
    /// Creates a stereo buffer view over `left` and `right` sample slices.
    ///
    /// If the slices differ in length, both are truncated to the shorter length so
    /// indexing and zipping never panic.
    pub fn new(left: &'a mut [f32], right: &'a mut [f32]) -> Self {
        let len = left.len().min(right.len());
        let left = left.get_mut(..len).unwrap_or(&mut []);
        let right = right.get_mut(..len).unwrap_or(&mut []);
        Self { left, right }
    }

    /// Number of stereo frames in this block.
    pub const fn frames(&self) -> usize {
        self.left.len()
    }

    /// Returns `true` when the buffer contains zero frames.
    pub const fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    /// Immutable access to the left channel samples.
    pub const fn left(&self) -> &[f32] {
        self.left
    }

    /// Immutable access to the right channel samples.
    pub const fn right(&self) -> &[f32] {
        self.right
    }

    /// Mutable access to both channels simultaneously without aliasing.
    pub fn channels_mut(&mut self) -> (&mut [f32], &mut [f32]) {
        (self.left, self.right)
    }

    /// Iterates mutably over `(left_sample, right_sample)` stereo frame pairs.
    pub fn iter_frames_mut(&mut self) -> impl Iterator<Item = (&mut f32, &mut f32)> {
        self.left.iter_mut().zip(self.right.iter_mut())
    }
}
