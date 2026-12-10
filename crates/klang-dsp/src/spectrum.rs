//! Lock-free audio tap and off-RT Hann-windowed log-spaced FFT spectrum analyzer.
//!
//! The RT audio thread only copies mono-summed samples into a wait-free SPSC ring buffer
//! ([`AudioTapProducer`]) when a telemetry subscriber is actively inspecting this node.
//! All FFT work runs off-RT inside [`SpectrumAnalyzer`].

use std::f32::consts::PI;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::buffer::AudioBuffer;
use crate::linear_to_db;

/// Default FFT window length in samples (~42.7 ms @ 48 kHz).
pub const DEFAULT_FFT_SIZE: usize = 2048;

/// Default number of log-spaced display spectrum bins (20 Hz .. 20 kHz).
pub const DEFAULT_SPECTRUM_BINS: usize = 64;

/// Default SPSC tap ring capacity in mono samples.
pub const DEFAULT_TAP_CAPACITY: usize = DEFAULT_FFT_SIZE * 4;

/// RT-side handle that pushes mono-summed samples into a lock-free ring buffer when enabled.
pub struct AudioTapProducer {
    producer: rtrb::Producer<f32>,
    enabled: Arc<AtomicBool>,
}

impl fmt::Debug for AudioTapProducer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioTapProducer")
            .field("enabled", &self.enabled.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl AudioTapProducer {
    /// Copies mono-summed samples from `buffer` into the ring buffer when tapping is enabled.
    ///
    /// Strictly wait-free: drops excess samples if the consumer falls behind, and does zero work
    /// when no telemetry client is inspecting this node.
    #[inline]
    pub fn push_if_enabled(&mut self, buffer: &AudioBuffer<'_>) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let left = buffer.left();
        let right = buffer.right();
        if right.is_empty() {
            let count = left.len().min(self.producer.slots());
            if count == 0 {
                return;
            }
            if let Ok(chunk) = self.producer.write_chunk_uninit(count) {
                chunk.fill_from_iter(left.iter().take(count).copied());
            }
            return;
        }
        let count = left.len().min(right.len()).min(self.producer.slots());
        if count == 0 {
            return;
        }
        if let Ok(chunk) = self.producer.write_chunk_uninit(count) {
            let mut pairs = left.iter().zip(right.iter());
            chunk.fill_from_iter(
                pairs
                    .by_ref()
                    .take(count)
                    .map(|(&l, &r)| f32::midpoint(l, r)),
            );
        }
    }
}

/// Off-RT consumer side of a lock-free audio tap.
pub struct AudioTapConsumer {
    consumer: rtrb::Consumer<f32>,
    enabled: Arc<AtomicBool>,
}

impl fmt::Debug for AudioTapConsumer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioTapConsumer")
            .field("enabled", &self.enabled.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl AudioTapConsumer {
    /// Enables sample tapping on the RT thread.
    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Relaxed);
    }

    /// Disables sample tapping on the RT thread.
    pub fn disable(&self) {
        self.enabled.store(false, Ordering::Relaxed);
    }

    /// Returns whether tapping is currently enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Drains all available samples from the ring buffer into `out`, returning how many were read.
    pub fn drain_into(&mut self, out: &mut Vec<f32>) -> usize {
        let mut count = 0;
        while let Ok(sample) = self.consumer.pop() {
            out.push(sample);
            count += 1;
        }
        count
    }
}

/// Creates a paired lock-free [`AudioTapProducer`] (RT thread) and [`AudioTapConsumer`] (off-RT).
pub fn audio_tap(capacity: usize) -> (AudioTapProducer, AudioTapConsumer) {
    let (producer, consumer) = rtrb::RingBuffer::new(capacity.max(64));
    let enabled = Arc::new(AtomicBool::new(false));
    (
        AudioTapProducer {
            producer,
            enabled: Arc::clone(&enabled),
        },
        AudioTapConsumer { consumer, enabled },
    )
}

/// Off-RT Hann-windowed log-spaced FFT spectrum analyzer.
pub struct SpectrumAnalyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    fft_size: usize,
    sample_rate_hz: f32,
    bin_count: usize,
    window: Vec<f32>,
    ring: Vec<f32>,
    write_pos: usize,
    time_buf: Vec<f32>,
    freq_buf: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Precomputed `[start_bin, end_bin)` index ranges into `freq_buf` for each log bin.
    bin_ranges: Vec<(usize, usize)>,
}

impl fmt::Debug for SpectrumAnalyzer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpectrumAnalyzer")
            .field("fft_size", &self.fft_size)
            .field("sample_rate_hz", &self.sample_rate_hz)
            .field("bin_count", &self.bin_count)
            .finish_non_exhaustive()
    }
}

impl SpectrumAnalyzer {
    /// Creates an off-RT [`SpectrumAnalyzer`] with `fft_size` (power of two, >= 64) and
    /// `bin_count` log-spaced output bins spanning `20 Hz .. 20 kHz`.
    pub fn new(fft_size: usize, sample_rate_hz: f32, bin_count: usize) -> Self {
        let fft_size = fft_size.max(64).next_power_of_two();
        let sr = crate::sanitize_sample_rate(sample_rate_hz);
        let bin_count = bin_count.clamp(8, 512);

        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(fft_size);
        let scratch = fft.make_scratch_vec();
        let freq_buf = fft.make_output_vec();

        let denom = usize_to_f32(fft_size.saturating_sub(1).max(1));
        let window: Vec<f32> = (0..fft_size)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * usize_to_f32(i) / denom).cos()))
            .collect();

        let bin_ranges = build_log_bin_ranges(fft_size, sr, bin_count);

        Self {
            fft,
            fft_size,
            sample_rate_hz: sr,
            bin_count,
            window,
            ring: vec![0.0; fft_size],
            write_pos: 0,
            time_buf: vec![0.0; fft_size],
            freq_buf,
            scratch,
            bin_ranges,
        }
    }

    /// Pushes mono time-domain samples into the rolling FFT window.
    pub fn push_samples(&mut self, samples: &[f32]) {
        for &sample in samples {
            if let Some(slot) = self.ring.get_mut(self.write_pos) {
                *slot = crate::sanitize_sample(sample);
            }
            self.write_pos = (self.write_pos + 1) % self.fft_size;
        }
    }

    /// Computes log-spaced spectrum magnitudes in dBFS (`[-120.0, 0.0]`) into `out`.
    pub fn compute_bins(&mut self, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(self.bin_count);

        // Linearize the ring buffer in chronological order and apply the Hann window.
        let (tail, head) = self.ring.split_at(self.write_pos);
        let ordered = head.iter().chain(tail.iter());
        for ((dst, &sample), &win) in self
            .time_buf
            .iter_mut()
            .zip(ordered)
            .zip(self.window.iter())
        {
            *dst = sample * win;
        }

        if self
            .fft
            .process_with_scratch(&mut self.time_buf, &mut self.freq_buf, &mut self.scratch)
            .is_err()
        {
            out.resize(self.bin_count, -120.0);
            return;
        }

        // Hann coherent gain compensation: 2.0 / (0.5 * N) = 4.0 / N.
        let scale = 4.0 / usize_to_f32(self.fft_size);
        for &(start, end) in &self.bin_ranges {
            let mut max_mag = 0.0_f32;
            if let Some(slice) = self.freq_buf.get(start..end) {
                for c in slice {
                    let mag = c.norm() * scale;
                    if mag > max_mag {
                        max_mag = mag;
                    }
                }
            }
            out.push(linear_to_db(max_mag).clamp(-120.0, 0.0));
        }
    }

    /// Returns the configured number of output spectrum bins.
    pub const fn bin_count(&self) -> usize {
        self.bin_count
    }
}

fn build_log_bin_ranges(
    fft_size: usize,
    sample_rate_hz: f32,
    bin_count: usize,
) -> Vec<(usize, usize)> {
    let nyquist = sample_rate_hz * 0.5;
    let min_hz = 20.0_f32;
    let max_hz = 20_000.0_f32.min(nyquist);
    let ratio = (max_hz / min_hz).max(1.01);
    let max_bin = fft_size / 2;
    let hz_per_bin = sample_rate_hz / usize_to_f32(fft_size);
    let count_f = usize_to_f32(bin_count);

    let mut ranges = Vec::with_capacity(bin_count);
    for i in 0..bin_count {
        let f0 = min_hz * ratio.powf(usize_to_f32(i) / count_f);
        let f1 = min_hz * ratio.powf(usize_to_f32(i + 1) / count_f);
        let start = f32_to_usize((f0 / hz_per_bin).floor()).clamp(1, max_bin);
        let end = f32_to_usize((f1 / hz_per_bin).ceil())
            .max(start + 1)
            .min(max_bin + 1);
        ranges.push((start, end));
    }
    ranges
}

#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "FFT sizes (<= 8192) and bin counts (<= 512) are exact in f32"
)]
const fn usize_to_f32(v: usize) -> f32 {
    v as f32
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "caller passes non-negative finite bin indices bounded by fft_size/2"
)]
fn f32_to_usize(v: f32) -> usize {
    if v <= 0.0 || !v.is_finite() {
        0
    } else {
        v as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_analyzer_detects_1khz_sine_peak() {
        let sr = 48_000.0_f32;
        let mut analyzer = SpectrumAnalyzer::new(DEFAULT_FFT_SIZE, sr, DEFAULT_SPECTRUM_BINS);
        let sine: Vec<f32> = (0..DEFAULT_FFT_SIZE)
            .map(|i| (2.0 * PI * 1_000.0 * usize_to_f32(i) / sr).sin())
            .collect();
        analyzer.push_samples(&sine);

        let mut bins = Vec::new();
        analyzer.compute_bins(&mut bins);
        assert_eq!(bins.len(), DEFAULT_SPECTRUM_BINS);
        assert!(bins.iter().all(|b| b.is_finite()));

        let (peak_idx, &peak_db) = bins
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .expect("non-empty bins");
        // 1 kHz is near log-midpoint between 20 Hz and 20 kHz (~bin 36 of 64).
        assert!((32..=40).contains(&peak_idx), "peak_idx={peak_idx}");
        assert!(peak_db > -6.0, "peak_db={peak_db}");
    }

    #[test]
    fn audio_tap_skips_when_disabled_and_transfers_when_enabled() {
        let (mut tx, mut rx) = audio_tap(256);
        let mut l = [0.5_f32; 16];
        let mut r = [0.5_f32; 16];
        let buf = AudioBuffer::new(&mut l, &mut r);

        tx.push_if_enabled(&buf);
        let mut drained = Vec::new();
        assert_eq!(rx.drain_into(&mut drained), 0);

        rx.enable();
        tx.push_if_enabled(&buf);
        assert_eq!(rx.drain_into(&mut drained), 16);
        assert!((drained[0] - 0.5).abs() < 1e-6);
    }
}
