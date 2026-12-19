//! Real-time safe uniform partitioned overlap-save FFT convolver (`.wav` / `.irs` IR loader).
//!
//! Impulse response loading and FFT partitioning happen strictly off-RT (in [`ConvolverEffect::new`]
//! or [`ConvolverEffect::from_ir_samples`]); [`AudioEffect::process`] performs zero heap
//! allocations, zero locks, and zero syscalls.

use std::fmt;
use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use klang_dsp::{
    AudioBuffer, AudioEffect, EffectDescriptor, ParameterDescriptor, db_to_linear, sanitize_param,
    sanitize_sample,
};
use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// Uniform partition size in samples (`FFT_SIZE = 2 * PART_SIZE = 512`).
const PART_SIZE: usize = 256;
const FFT_SIZE: usize = PART_SIZE * 2;
const SPECTRUM_LEN: usize = PART_SIZE + 1;
/// Hard safety cap on IR file size (16 MiB) and duration (8 seconds @ 48 kHz = 384k samples).
const MAX_IR_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IR_SAMPLES_PER_CHANNEL: usize = 384_000;

const PARAM_GAIN_DB: ParameterDescriptor = klang_dsp::builtin::CONVOLVER_GAIN_DB;
const PARAM_MIX: ParameterDescriptor = klang_dsp::builtin::CONVOLVER_MIX;

/// Static descriptor for [`ConvolverEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::CONVOLVER_DESCRIPTOR;

struct ChannelConvolver {
    ir_parts: Vec<Box<[Complex32]>>,
    fdl: Vec<Box<[Complex32]>>,
    fdl_head: usize,
    in_buf: Box<[f32]>,
    out_buf: Box<[f32]>,
    accum: Box<[Complex32]>,
    fft_scratch: Box<[Complex32]>,
    ifft_scratch: Box<[Complex32]>,
    pos: usize,
}

impl ChannelConvolver {
    fn new(ir: &[f32], r2c: &dyn RealToComplex<f32>, c2r: &dyn ComplexToReal<f32>) -> Self {
        let clamped_len = ir.len().min(MAX_IR_SAMPLES_PER_CHANNEL);
        let num_parts = clamped_len.div_ceil(PART_SIZE).max(1);
        let scale = 1.0 / {
            #[expect(
                clippy::cast_precision_loss,
                clippy::as_conversions,
                reason = "FFT_SIZE (512) is exact in f32"
            )]
            {
                FFT_SIZE as f32
            }
        };

        let mut ir_parts = Vec::with_capacity(num_parts);
        let mut fdl = Vec::with_capacity(num_parts);
        let mut time_buf = vec![0.0_f32; FFT_SIZE];
        let mut scratch = vec![Complex32::new(0.0, 0.0); r2c.get_scratch_len()];

        for p in 0..num_parts {
            time_buf.fill(0.0);
            let start = p * PART_SIZE;
            let end = (start + PART_SIZE).min(clamped_len);
            if let (Some(src), Some(dst)) = (ir.get(start..end), time_buf.get_mut(..(end - start)))
            {
                for (d, &s) in dst.iter_mut().zip(src.iter()) {
                    *d = sanitize_sample(s) * scale;
                }
            }
            let mut spec = vec![Complex32::new(0.0, 0.0); SPECTRUM_LEN].into_boxed_slice();
            drop(r2c.process_with_scratch(&mut time_buf, &mut spec, &mut scratch));
            ir_parts.push(spec);
            fdl.push(vec![Complex32::new(0.0, 0.0); SPECTRUM_LEN].into_boxed_slice());
        }

        Self {
            ir_parts,
            fdl,
            fdl_head: 0,
            in_buf: vec![0.0; FFT_SIZE].into_boxed_slice(),
            out_buf: vec![0.0; FFT_SIZE].into_boxed_slice(),
            accum: vec![Complex32::new(0.0, 0.0); SPECTRUM_LEN].into_boxed_slice(),
            fft_scratch: vec![Complex32::new(0.0, 0.0); r2c.get_scratch_len()].into_boxed_slice(),
            ifft_scratch: vec![Complex32::new(0.0, 0.0); c2r.get_scratch_len()].into_boxed_slice(),
            pos: 0,
        }
    }

    fn reset(&mut self) {
        for slot in &mut self.fdl {
            slot.fill(Complex32::new(0.0, 0.0));
        }
        self.fdl_head = 0;
        self.in_buf.fill(0.0);
        self.out_buf.fill(0.0);
        self.accum.fill(Complex32::new(0.0, 0.0));
        self.pos = 0;
    }

    #[inline]
    fn process_sample(
        &mut self,
        input: f32,
        r2c: &dyn RealToComplex<f32>,
        c2r: &dyn ComplexToReal<f32>,
    ) -> f32 {
        let out = self
            .out_buf
            .get(PART_SIZE + self.pos)
            .copied()
            .unwrap_or(0.0);
        if let Some(slot) = self.in_buf.get_mut(PART_SIZE + self.pos) {
            *slot = input;
        }
        self.pos += 1;
        if self.pos >= PART_SIZE {
            self.process_block(r2c, c2r);
            self.pos = 0;
        }
        out
    }

    fn process_block(&mut self, r2c: &dyn RealToComplex<f32>, c2r: &dyn ComplexToReal<f32>) {
        let num_parts = self.ir_parts.len();
        if num_parts == 0 {
            return;
        }
        // Forward FFT of [prev_block | curr_block] into fdl[fdl_head].
        let mut time_copy = [0.0_f32; FFT_SIZE];
        time_copy.copy_from_slice(&self.in_buf);
        if let Some(head_slot) = self.fdl.get_mut(self.fdl_head) {
            drop(r2c.process_with_scratch(&mut time_copy, head_slot, &mut self.fft_scratch));
        }

        // Complex multiply-accumulate across all IR partitions.
        self.accum.fill(Complex32::new(0.0, 0.0));
        for p in 0..num_parts {
            let fdl_idx = (self.fdl_head + num_parts - p) % num_parts;
            if let (Some(x_spec), Some(h_spec)) = (self.fdl.get(fdl_idx), self.ir_parts.get(p)) {
                for ((acc, &x), &h) in self.accum.iter_mut().zip(x_spec.iter()).zip(h_spec.iter()) {
                    *acc += x * h;
                }
            }
        }

        // Inverse FFT -> valid linear convolution output sits in out_buf[PART_SIZE..FFT_SIZE].
        drop(c2r.process_with_scratch(&mut self.accum, &mut self.out_buf, &mut self.ifft_scratch));

        // Shift input overlap: copy second half to first half for next overlap-save block.
        self.in_buf.copy_within(PART_SIZE..FFT_SIZE, 0);
        self.fdl_head = (self.fdl_head + 1) % num_parts;
    }
}

/// Real-time safe stereo uniform partitioned FFT convolver.
pub struct ConvolverEffect {
    gain_db: f32,
    mix: f32,
    r2c: Arc<dyn RealToComplex<f32>>,
    c2r: Arc<dyn ComplexToReal<f32>>,
    ir_sample_rate_hz: f32,
    prepared_rate_hz: f32,
    raw_left: Vec<f32>,
    raw_right: Vec<f32>,
    left: Option<ChannelConvolver>,
    right: Option<ChannelConvolver>,
    dry_delay_l: Box<[f32]>,
    dry_delay_r: Box<[f32]>,
    dry_pos: usize,
}

impl fmt::Debug for ConvolverEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvolverEffect")
            .field("gain_db", &self.gain_db)
            .field("mix", &self.mix)
            .field("loaded", &self.left.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for ConvolverEffect {
    fn default() -> Self {
        Self::passthrough(PARAM_GAIN_DB.default, PARAM_MIX.default)
    }
}

impl ConvolverEffect {
    /// Validates that `path` points to a readable, decodable WAV / `.irs` impulse response file.
    ///
    /// # Errors
    /// Returns a human-readable error if the file cannot be opened, exceeds the size limit,
    /// or is not a supported mono/stereo PCM/float WAV file.
    pub fn validate_ir_file(path: &str) -> Result<(), String> {
        load_wav_ir(Path::new(path))
            .map(|_| ())
            .ok_or_else(|| format!("failed to load WAV impulse response from {path:?}"))
    }

    /// Creates a convolver by loading a `.wav` / `.irs` file from `ir_path` off-RT.
    /// Falls back to clean passthrough if `ir_path` is empty or cannot be decoded.
    pub fn from_file(ir_path: &str, gain_db: f32, mix: f32) -> Self {
        if ir_path.trim().is_empty() {
            return Self::passthrough(gain_db, mix);
        }
        match load_wav_ir(Path::new(ir_path)) {
            Some((sample_rate_hz, ir_l, ir_r)) => {
                Self::from_ir_samples_with_rate(&ir_l, &ir_r, sample_rate_hz, gain_db, mix)
            }
            None => Self::passthrough(gain_db, mix),
        }
    }

    /// Creates a convolver directly from pre-decoded mono/stereo impulse response slices
    /// (assumed to match the graph sample rate).
    pub fn from_ir_samples(ir_l: &[f32], ir_r: &[f32], gain_db: f32, mix: f32) -> Self {
        Self::from_ir_samples_with_rate(ir_l, ir_r, 0.0, gain_db, mix)
    }

    fn from_ir_samples_with_rate(
        ir_l: &[f32],
        ir_r: &[f32],
        ir_sample_rate_hz: f32,
        gain_db: f32,
        mix: f32,
    ) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(FFT_SIZE);
        let c2r = planner.plan_fft_inverse(FFT_SIZE);
        // A mono impulse response is mirrored to both channels; a single provided side is
        // treated as mono rather than silently disabling convolution.
        let left_ir = if ir_l.is_empty() { ir_r } else { ir_l };
        let right_ir = if ir_r.is_empty() { ir_l } else { ir_r };
        let left = (!left_ir.is_empty())
            .then(|| ChannelConvolver::new(left_ir, r2c.as_ref(), c2r.as_ref()));
        let right = (!right_ir.is_empty())
            .then(|| ChannelConvolver::new(right_ir, r2c.as_ref(), c2r.as_ref()));
        Self {
            gain_db: sanitize_param(
                gain_db,
                PARAM_GAIN_DB.default,
                PARAM_GAIN_DB.min,
                PARAM_GAIN_DB.max,
            ),
            mix: sanitize_param(mix, PARAM_MIX.default, PARAM_MIX.min, PARAM_MIX.max),
            r2c,
            c2r,
            ir_sample_rate_hz,
            prepared_rate_hz: ir_sample_rate_hz,
            raw_left: left_ir.to_vec(),
            raw_right: right_ir.to_vec(),
            left,
            right,
            dry_delay_l: vec![0.0; PART_SIZE].into_boxed_slice(),
            dry_delay_r: vec![0.0; PART_SIZE].into_boxed_slice(),
            dry_pos: 0,
        }
    }

    fn passthrough(gain_db: f32, mix: f32) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(FFT_SIZE);
        let c2r = planner.plan_fft_inverse(FFT_SIZE);
        Self {
            gain_db: sanitize_param(
                gain_db,
                PARAM_GAIN_DB.default,
                PARAM_GAIN_DB.min,
                PARAM_GAIN_DB.max,
            ),
            mix: sanitize_param(mix, PARAM_MIX.default, PARAM_MIX.min, PARAM_MIX.max),
            r2c,
            c2r,
            ir_sample_rate_hz: 0.0,
            prepared_rate_hz: 0.0,
            raw_left: Vec::new(),
            raw_right: Vec::new(),
            left: None,
            right: None,
            dry_delay_l: vec![0.0; PART_SIZE].into_boxed_slice(),
            dry_delay_r: vec![0.0; PART_SIZE].into_boxed_slice(),
            dry_pos: 0,
        }
    }
}

impl AudioEffect for ConvolverEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        let target_rate = klang_dsp::sanitize_sample_rate(sample_rate_hz);
        if self.ir_sample_rate_hz > 0.0
            && !self.raw_left.is_empty()
            && (self.prepared_rate_hz - target_rate).abs() > 0.5
        {
            let resampled_l = resample_ir(&self.raw_left, self.ir_sample_rate_hz, target_rate);
            let resampled_r = resample_ir(&self.raw_right, self.ir_sample_rate_hz, target_rate);
            self.left = (!resampled_l.is_empty())
                .then(|| ChannelConvolver::new(&resampled_l, self.r2c.as_ref(), self.c2r.as_ref()));
            self.right = (!resampled_r.is_empty())
                .then(|| ChannelConvolver::new(&resampled_r, self.r2c.as_ref(), self.c2r.as_ref()));
            self.prepared_rate_hz = target_rate;
        }
        self.reset();
    }

    fn reset(&mut self) {
        if let Some(ch) = self.left.as_mut() {
            ch.reset();
        }
        if let Some(ch) = self.right.as_mut() {
            ch.reset();
        }
        self.dry_delay_l.fill(0.0);
        self.dry_delay_r.fill(0.0);
        self.dry_pos = 0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let chans = buffer.channels_mut();
        if let Some((left, tail)) = chans.split_first_mut() {
            if let Some(right) = tail.first_mut() {
                self.process_stereo_pair(left, right);
                for extra in tail.iter_mut().skip(1) {
                    sanitize_channel(extra);
                }
            } else {
                self.process_mono_channel(left);
            }
        }
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "gain_db" => {
                self.gain_db = PARAM_GAIN_DB.clamp(value);
                true
            }
            "mix" => {
                self.mix = PARAM_MIX.clamp(value);
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "gain_db" => Some(self.gain_db),
            "mix" => Some(self.mix),
            _ => None,
        }
    }

    fn latency_samples(&self) -> usize {
        if self.left.is_some() || self.right.is_some() {
            PART_SIZE
        } else {
            0
        }
    }
}

impl ConvolverEffect {
    fn process_stereo_pair(&mut self, left: &mut [f32], right: &mut [f32]) {
        let (Some(left_conv), Some(right_conv)) = (self.left.as_mut(), self.right.as_mut()) else {
            sanitize_channel(left);
            sanitize_channel(right);
            return;
        };
        let wet_gain = db_to_linear(self.gain_db) * self.mix;
        let dry_gain = 1.0 - self.mix;

        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let xl = sanitize_sample(*l);
            let xr = sanitize_sample(*r);
            let dry_l = self.dry_delay_l.get(self.dry_pos).copied().unwrap_or(0.0);
            let dry_r = self.dry_delay_r.get(self.dry_pos).copied().unwrap_or(0.0);
            if let Some(slot) = self.dry_delay_l.get_mut(self.dry_pos) {
                *slot = xl;
            }
            if let Some(slot) = self.dry_delay_r.get_mut(self.dry_pos) {
                *slot = xr;
            }
            self.dry_pos = (self.dry_pos + 1) % PART_SIZE;
            let wl = left_conv.process_sample(xl, self.r2c.as_ref(), self.c2r.as_ref());
            let wr = right_conv.process_sample(xr, self.r2c.as_ref(), self.c2r.as_ref());
            *l = dry_l * dry_gain + sanitize_sample(wl) * wet_gain;
            *r = dry_r * dry_gain + sanitize_sample(wr) * wet_gain;
        }
    }

    fn process_mono_channel(&mut self, mono: &mut [f32]) {
        let wet_gain = db_to_linear(self.gain_db) * self.mix;
        let dry_gain = 1.0 - self.mix;
        if let Some(left_conv) = self.left.as_mut() {
            for sample in &mut *mono {
                let x = sanitize_sample(*sample);
                let dry = self.dry_delay_l.get(self.dry_pos).copied().unwrap_or(0.0);
                if let Some(slot) = self.dry_delay_l.get_mut(self.dry_pos) {
                    *slot = x;
                }
                self.dry_pos = (self.dry_pos + 1) % PART_SIZE;
                let wet = left_conv.process_sample(x, self.r2c.as_ref(), self.c2r.as_ref());
                *sample = dry * dry_gain + sanitize_sample(wet) * wet_gain;
            }
        } else if let Some(right_conv) = self.right.as_mut() {
            for sample in &mut *mono {
                let x = sanitize_sample(*sample);
                let dry = self.dry_delay_r.get(self.dry_pos).copied().unwrap_or(0.0);
                if let Some(slot) = self.dry_delay_r.get_mut(self.dry_pos) {
                    *slot = x;
                }
                self.dry_pos = (self.dry_pos + 1) % PART_SIZE;
                let wet = right_conv.process_sample(x, self.r2c.as_ref(), self.c2r.as_ref());
                *sample = dry * dry_gain + sanitize_sample(wet) * wet_gain;
            }
        } else {
            sanitize_channel(mono);
        }
    }
}

fn sanitize_channel(channel: &mut [f32]) {
    for sample in channel {
        *sample = sanitize_sample(*sample);
    }
}

/// Off-RT cubic Hermite resampler for impulse responses when the WAV sample rate differs
/// from PipeWire's active graph clock rate. Preserves DC gain (`sum(h)`).
fn resample_ir(input: &[f32], src_rate: f32, dst_rate: f32) -> Vec<f32> {
    if input.is_empty() || src_rate <= 0.0 || dst_rate <= 0.0 {
        return Vec::new();
    }
    if (src_rate - dst_rate).abs() <= 0.5 {
        return input.to_vec();
    }
    let ratio = f64::from(src_rate) / f64::from(dst_rate);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "bounded resampled IR length"
    )]
    let out_len =
        (((input.len() as f64) / ratio).round() as usize).clamp(1, MAX_IR_SAMPLES_PER_CHANNEL);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "energy scaling ratio fits in f32"
    )]
    let scale = ratio as f32;
    let mut out = Vec::with_capacity(out_len);
    let last = input.len() - 1;
    for i in 0..out_len {
        #[expect(
            clippy::cast_precision_loss,
            clippy::as_conversions,
            reason = "sample index to f64"
        )]
        let pos = (i as f64) * ratio;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::as_conversions,
            reason = "non-negative sample index"
        )]
        let idx = (pos.floor() as usize).min(last);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::as_conversions,
            reason = "fractional sample offset in [0, 1)"
        )]
        let t = (pos - pos.floor()) as f32;
        let y0 = input.get(idx.saturating_sub(1)).copied().unwrap_or(0.0);
        let y1 = input.get(idx).copied().unwrap_or(0.0);
        let y2 = input.get((idx + 1).min(last)).copied().unwrap_or(0.0);
        let y3 = input.get((idx + 2).min(last)).copied().unwrap_or(0.0);
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        let sample = ((c3 * t + c2) * t + c1) * t + c0;
        out.push(sanitize_sample(sample * scale));
    }
    out
}

/// Minimal zero-dependency RIFF WAV / `.irs` decoder supporting PCM 16/24/32-bit, IEEE 32-bit
/// float, and `WAVE_FORMAT_EXTENSIBLE` (0xFFFE) mono or stereo impulse responses.
fn load_wav_ir(path: &Path) -> Option<(f32, Vec<f32>, Vec<f32>)> {
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_IR_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_IR_FILE_BYTES {
        return None;
    }
    decode_wav_bytes(&bytes)
}

fn decode_wav_bytes(bytes: &[u8]) -> Option<(f32, Vec<f32>, Vec<f32>)> {
    if bytes.len() < 44 || bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut audio_format = 0_u16;
    let mut channels = 0_u16;
    let mut sample_rate = 0_u32;
    let mut bits_per_sample = 0_u16;
    let mut data_slice: Option<&[u8]> = None;

    let mut offset = 12_usize;
    while offset + 8 <= bytes.len() {
        let chunk_id = bytes.get(offset..offset + 4)?;
        let chunk_len = usize::try_from(u32::from_le_bytes(
            bytes.get(offset + 4..offset + 8)?.try_into().ok()?,
        ))
        .ok()?;
        let payload_start = offset + 8;
        let payload_end = payload_start.checked_add(chunk_len)?.min(bytes.len());
        let payload = bytes.get(payload_start..payload_end)?;

        if chunk_id == b"fmt " && payload.len() >= 16 {
            let raw_format = u16::from_le_bytes(payload.get(0..2)?.try_into().ok()?);
            channels = u16::from_le_bytes(payload.get(2..4)?.try_into().ok()?);
            sample_rate = u32::from_le_bytes(payload.get(4..8)?.try_into().ok()?);
            bits_per_sample = u16::from_le_bytes(payload.get(14..16)?.try_into().ok()?);
            // WAVE_FORMAT_EXTENSIBLE (0xFFFE) stores the real format tag in the first 2 bytes
            // of the SubFormat GUID at byte offset 24 of the `fmt ` chunk.
            audio_format = if raw_format == 0xFFFE && payload.len() >= 40 {
                u16::from_le_bytes(payload.get(24..26)?.try_into().ok()?)
            } else {
                raw_format
            };
        } else if chunk_id == b"data" {
            data_slice = Some(payload);
        }

        // RIFF chunks are word-aligned (padded to even byte boundary).
        offset = payload_end + (chunk_len & 1);
    }

    let data = data_slice?;
    if channels == 0 || channels > 2 || sample_rate == 0 {
        return None;
    }
    let bytes_per_sample = usize::from(bits_per_sample / 8);
    if bytes_per_sample == 0 {
        return None;
    }
    let frame_bytes = bytes_per_sample * usize::from(channels);
    let total_frames = (data.len() / frame_bytes).min(MAX_IR_SAMPLES_PER_CHANNEL);
    if total_frames == 0 {
        return None;
    }

    let mut left = Vec::with_capacity(total_frames);
    let mut right = Vec::with_capacity(total_frames);
    for frame in 0..total_frames {
        let base = frame * frame_bytes;
        let l = decode_sample(
            data.get(base..base + bytes_per_sample)?,
            audio_format,
            bits_per_sample,
        )?;
        let r = if channels == 2 {
            decode_sample(
                data.get(base + bytes_per_sample..base + frame_bytes)?,
                audio_format,
                bits_per_sample,
            )?
        } else {
            l
        };
        left.push(l);
        right.push(r);
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "standard audio sample rates fit cleanly in f32"
    )]
    let rate_f32 = sample_rate as f32;
    Some((rate_f32, left, right))
}

fn decode_sample(raw: &[u8], audio_format: u16, bits_per_sample: u16) -> Option<f32> {
    match (audio_format, bits_per_sample) {
        // PCM 16-bit signed
        (1, 16) => {
            let s = i16::from_le_bytes(raw.try_into().ok()?);
            Some(f32::from(s) / 32_768.0)
        }
        // PCM 24-bit signed
        (1, 24) => {
            let b0 = i32::from(*raw.first()?);
            let b1 = i32::from(*raw.get(1)?);
            let b2 = i32::from(*raw.get(2)?);
            let shifted = ((b2 << 24) | (b1 << 16) | (b0 << 8)) >> 8;
            #[expect(
                clippy::cast_precision_loss,
                clippy::as_conversions,
                reason = "24-bit PCM fits exactly in f32 mantissa"
            )]
            let norm = (shifted as f32) / 8_388_608.0;
            Some(norm)
        }
        // PCM 32-bit signed
        (1, 32) => {
            let s = i32::from_le_bytes(raw.try_into().ok()?);
            #[expect(
                clippy::cast_precision_loss,
                clippy::as_conversions,
                reason = "32-bit PCM normalization to f32"
            )]
            let norm = (s as f32) / 2_147_483_648.0;
            Some(norm)
        }
        // IEEE 32-bit float
        (3, 32) => Some(sanitize_sample(f32::from_le_bytes(raw.try_into().ok()?))),
        _ => None,
    }
}
