//! Non-allocating N-channel planar audio buffer passed into real-time [`crate::AudioEffect::process`] calls.

/// Maximum number of planar channels supported by [`AudioBuffer`] without heap allocation.
pub const MAX_AUDIO_CHANNELS: usize = 8;

/// Mutable N-channel planar audio block (up to [`MAX_AUDIO_CHANNELS`] equal-length slices).
///
/// Designed for PipeWire `pw_filter` callbacks: zero heap allocations, zero copies.
#[derive(Debug)]
pub struct AudioBuffer<'a> {
    channels: [&'a mut [f32]; MAX_AUDIO_CHANNELS],
    channel_count: usize,
    frames: usize,
}

impl<'a> AudioBuffer<'a> {
    /// Creates a stereo buffer view over `left` and `right` sample slices.
    ///
    /// If the slices differ in length, both are truncated to the shorter length so
    /// indexing and zipping never panic.
    pub fn new(left: &'a mut [f32], right: &'a mut [f32]) -> Self {
        let frames = left.len().min(right.len());
        let mut channels: [&'a mut [f32]; MAX_AUDIO_CHANNELS] = Default::default();
        if let Some(slot) = channels.get_mut(0) {
            *slot = left.get_mut(..frames).unwrap_or(&mut []);
        }
        if let Some(slot) = channels.get_mut(1) {
            *slot = right.get_mut(..frames).unwrap_or(&mut []);
        }
        Self {
            channels,
            channel_count: 2,
            frames,
        }
    }

    /// Creates an N-channel planar buffer view from `input` (clamped to [`MAX_AUDIO_CHANNELS`]
    /// channels and truncated to the shortest channel length).
    pub fn from_channels(input: &'a mut [&mut [f32]]) -> Self {
        let channel_count = input.len().min(MAX_AUDIO_CHANNELS);
        let frames = input
            .get(..channel_count)
            .and_then(|chs| chs.iter().map(|c| c.len()).min())
            .unwrap_or(0);
        let mut channels: [&'a mut [f32]; MAX_AUDIO_CHANNELS] = Default::default();
        for (dst, src) in channels
            .iter_mut()
            .zip(input.iter_mut().take(channel_count))
        {
            *dst = src.get_mut(..frames).unwrap_or(&mut []);
        }
        Self {
            channels,
            channel_count,
            frames,
        }
    }

    /// Number of audio channels in this buffer.
    pub const fn channel_count(&self) -> usize {
        self.channel_count
    }

    /// Number of sample frames per channel in this block.
    pub const fn frames(&self) -> usize {
        self.frames
    }

    /// Returns `true` when the buffer contains zero channels or zero frames.
    pub const fn is_empty(&self) -> bool {
        self.channel_count == 0 || self.frames == 0
    }

    /// Immutable access to channel `index`, or `None` if out of bounds.
    pub fn channel(&self, index: usize) -> Option<&[f32]> {
        if index >= self.channel_count {
            return None;
        }
        self.channels.get(index).map(|c| &**c)
    }

    /// Mutable access to channel `index`, or `None` if out of bounds.
    pub fn channel_mut(&mut self, index: usize) -> Option<&mut [f32]> {
        if index >= self.channel_count {
            return None;
        }
        self.channels.get_mut(index).map(|c| &mut **c)
    }

    /// Immutable slice of active channel buffers.
    pub fn channels(&self) -> &[&'a mut [f32]] {
        self.channels.get(..self.channel_count).unwrap_or(&[])
    }

    /// Mutable slice of active channel buffers.
    pub fn channels_mut(&mut self) -> &mut [&'a mut [f32]] {
        self.channels
            .get_mut(..self.channel_count)
            .unwrap_or(&mut [])
    }

    /// Immutable access to channel 0 (left), or an empty slice if no channels exist.
    pub fn left(&self) -> &[f32] {
        self.channel(0).unwrap_or(&[])
    }

    /// Immutable access to channel 1 (right), or an empty slice if fewer than 2 channels exist.
    pub fn right(&self) -> &[f32] {
        self.channel(1).unwrap_or(&[])
    }

    /// Mutable access to the first two channels simultaneously without aliasing, or `None` when
    /// `channel_count() < 2`.
    pub fn stereo_mut(&mut self) -> Option<(&mut [f32], &mut [f32])> {
        if self.channel_count < 2 {
            return None;
        }
        let (head, tail) = self.channels.split_at_mut(1);
        let left = head.first_mut()?;
        let right = tail.first_mut()?;
        Some((left, right))
    }

    /// Iterates mutably over `(left_sample, right_sample)` stereo frame pairs (empty when
    /// `channel_count() < 2`).
    pub fn iter_frames_mut(&mut self) -> impl Iterator<Item = (&mut f32, &mut f32)> {
        let (left, right) = self.stereo_mut().unwrap_or((&mut [], &mut []));
        left.iter_mut().zip(right.iter_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_channels_supports_multichannel_and_truncates_to_shortest() {
        let mut c0 = [1.0_f32; 8];
        let mut c1 = [2.0_f32; 6];
        let mut c2 = [3.0_f32; 10];
        let mut c3 = [4.0_f32; 7];
        let mut chans: [&mut [f32]; 4] = [&mut c0, &mut c1, &mut c2, &mut c3];

        let mut buf = AudioBuffer::from_channels(&mut chans);
        assert_eq!(buf.channel_count(), 4);
        assert_eq!(buf.frames(), 6);
        assert!(!buf.is_empty());
        assert_eq!(buf.channel(2).unwrap().len(), 6);
        assert!(buf.channel(4).is_none());

        let (l, r) = buf.stereo_mut().unwrap();
        l[0] = 10.0;
        r[0] = 20.0;
        assert_eq!(buf.left()[0], 10.0);
        assert_eq!(buf.right()[0], 20.0);
    }

    #[test]
    fn mono_buffer_reports_none_for_stereo_mut() {
        let mut mono = [0.5_f32; 4];
        let mut chans: [&mut [f32]; 1] = [&mut mono];
        let mut buf = AudioBuffer::from_channels(&mut chans);
        assert_eq!(buf.channel_count(), 1);
        assert_eq!(buf.frames(), 4);
        assert!(buf.stereo_mut().is_none());
    }
}
