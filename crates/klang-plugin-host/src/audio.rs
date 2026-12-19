//! Shared stereo buffer routing, block chunking, and input validation for plugin hosts.

use std::ffi::CString;

use klang_dsp::ExternalPluginError;

/// Validates that `sample_rate_hz` is finite and strictly positive.
pub(crate) fn validate_sample_rate(sample_rate_hz: f32) -> Result<(), ExternalPluginError> {
    if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
        return Err(ExternalPluginError::InvalidId(format!(
            "invalid sample rate {sample_rate_hz}"
        )));
    }
    Ok(())
}

/// Validates that `plugin_id` is non-empty and contains no interior NUL bytes.
pub(crate) fn validate_plugin_id(plugin_id: &str) -> Result<CString, ExternalPluginError> {
    if plugin_id.trim().is_empty() {
        return Err(ExternalPluginError::InvalidId(
            "plugin ID must not be empty".to_owned(),
        ));
    }
    CString::new(plugin_id).map_err(|_err| {
        ExternalPluginError::InvalidId(format!("plugin ID contains NUL byte: {plugin_id}"))
    })
}

/// Processes a stereo buffer in fixed-size chunks up to `max_frames` (zero allocations).
pub(crate) fn process_stereo_blocks<F>(
    left: &mut [f32],
    right: &mut [f32],
    max_frames: usize,
    mut process_chunk: F,
) -> bool
where
    F: FnMut(&mut [f32], &mut [f32]) -> bool,
{
    let len = left.len().min(right.len());
    if len == 0 {
        return true;
    }
    let chunk = max_frames.max(1);
    let (Some(left_slice), Some(right_slice)) = (left.get_mut(..len), right.get_mut(..len)) else {
        return false;
    };
    for (l_chunk, r_chunk) in left_slice
        .chunks_mut(chunk)
        .zip(right_slice.chunks_mut(chunk))
    {
        if !process_chunk(l_chunk, r_chunk) {
            return false;
        }
    }
    true
}

/// Maps stereo input slices into a plugin's channel buffers (mono downmix for 1ch, stereo +
/// zeroed extra channels for >= 2ch), flattening channels across ports in port order.
pub(crate) fn copy_stereo_to_channel_iter<'a, I>(
    src_l: &[f32],
    src_r: &[f32],
    channels: I,
    total_channels: usize,
    len: usize,
) where
    I: IntoIterator<Item = &'a mut Vec<f32>>,
{
    let mut channels = channels.into_iter();
    if total_channels == 1 {
        if let Some(mono) = channels.next().and_then(|b| b.get_mut(..len)) {
            for ((dst, &l), &r) in mono.iter_mut().zip(src_l).zip(src_r) {
                *dst = f32::midpoint(l, r);
            }
        }
    } else {
        if let Some(in_l) = channels.next().and_then(|b| b.get_mut(..len)) {
            in_l.copy_from_slice(src_l);
        }
        if let Some(in_r) = channels.next().and_then(|b| b.get_mut(..len)) {
            in_r.copy_from_slice(src_r);
        }
        for extra in channels {
            if let Some(slice) = extra.get_mut(..len) {
                slice.fill(0.0);
            }
        }
    }
}

/// Maps stereo input slices into a plugin's flat channel buffers (mono downmix for 1ch,
/// stereo + zeroed extra channels for >= 2ch).
pub(crate) fn copy_stereo_to_channels(
    src_l: &[f32],
    src_r: &[f32],
    channels: &mut [Vec<f32>],
    len: usize,
) {
    let total = channels.len();
    copy_stereo_to_channel_iter(src_l, src_r, channels.iter_mut(), total, len);
}

/// Maps a plugin's output channel buffers back to stereo slices (mono duplicated to both L
/// and R), flattening channels across ports in port order.
pub(crate) fn copy_channel_iter_to_stereo<'a, I>(
    channels: I,
    total_channels: usize,
    dst_l: &mut [f32],
    dst_r: &mut [f32],
    len: usize,
) where
    I: IntoIterator<Item = &'a Vec<f32>>,
{
    let mut channels = channels.into_iter();
    if total_channels == 1 {
        if let Some(mono) = channels.next().and_then(|b| b.get(..len)) {
            dst_l.copy_from_slice(mono);
            dst_r.copy_from_slice(mono);
        }
    } else {
        if let Some(out_l) = channels.next().and_then(|b| b.get(..len)) {
            dst_l.copy_from_slice(out_l);
        }
        if let Some(out_r) = channels.next().and_then(|b| b.get(..len)) {
            dst_r.copy_from_slice(out_r);
        }
    }
}

/// Maps a plugin's flat output channel buffers back to stereo slices (mono duplicated to both
/// L and R).
pub(crate) fn copy_channels_to_stereo(
    channels: &[Vec<f32>],
    dst_l: &mut [f32],
    dst_r: &mut [f32],
    len: usize,
) {
    let total = channels.len();
    copy_channel_iter_to_stereo(channels.iter(), total, dst_l, dst_r, len);
}

/// Zeroes the first `len` frames of every channel buffer.
pub(crate) fn zero_channels(channels: &mut [Vec<f32>], len: usize) {
    for ch in channels {
        if let Some(slice) = ch.get_mut(..len) {
            slice.fill(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sample_rate_and_plugin_id() {
        assert!(validate_sample_rate(48_000.0).is_ok());
        assert!(matches!(
            validate_sample_rate(0.0),
            Err(ExternalPluginError::InvalidId(_))
        ));
        assert!(matches!(
            validate_sample_rate(f32::NAN),
            Err(ExternalPluginError::InvalidId(_))
        ));
        assert!(validate_plugin_id("com.example.plugin").is_ok());
        assert!(matches!(
            validate_plugin_id("   "),
            Err(ExternalPluginError::InvalidId(_))
        ));
        assert!(matches!(
            validate_plugin_id("bad\0id"),
            Err(ExternalPluginError::InvalidId(_))
        ));
    }

    #[test]
    fn stereo_routing_handles_mono_and_multichannel() {
        let src_l = [0.2_f32, 0.4, 0.6];
        let src_r = [0.6_f32, 0.8, 1.0];

        let mut mono = vec![vec![0.0_f32; 3]];
        copy_stereo_to_channels(&src_l, &src_r, &mut mono, 3);
        assert!((mono[0][0] - 0.4).abs() < 1e-6);
        assert!((mono[0][2] - 0.8).abs() < 1e-6);

        let mut dst_l = [0.0_f32; 3];
        let mut dst_r = [0.0_f32; 3];
        copy_channels_to_stereo(&mono, &mut dst_l, &mut dst_r, 3);
        assert_eq!(dst_l, dst_r);

        let mut quad = vec![vec![1.0_f32; 3]; 4];
        copy_stereo_to_channels(&src_l, &src_r, &mut quad, 3);
        assert_eq!(quad[0], src_l);
        assert_eq!(quad[1], src_r);
        assert_eq!(quad[2], [0.0; 3]);
        assert_eq!(quad[3], [0.0; 3]);
    }

    #[test]
    fn stereo_routing_flattens_multiport_channels() {
        let src_l = [0.25_f32; 2];
        let src_r = [-0.5_f32; 2];
        let mut ports = [
            vec![vec![1.0_f32; 2]],
            vec![vec![1.0_f32; 2], vec![1.0_f32; 2]],
        ];
        let total = ports.iter().map(Vec::len).sum::<usize>();
        copy_stereo_to_channel_iter(
            &src_l,
            &src_r,
            ports.iter_mut().flat_map(|port| port.iter_mut()),
            total,
            2,
        );
        assert_eq!(ports[0][0], src_l);
        assert_eq!(ports[1][0], src_r);
        assert_eq!(ports[1][1], [0.0; 2]);

        let mut dst_l = [0.0_f32; 2];
        let mut dst_r = [0.0_f32; 2];
        copy_channel_iter_to_stereo(
            ports.iter().flat_map(|port| port.iter()),
            total,
            &mut dst_l,
            &mut dst_r,
            2,
        );
        assert_eq!(dst_l, src_l);
        assert_eq!(dst_r, src_r);
    }
}
