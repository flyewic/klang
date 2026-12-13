//! Thread-safe telemetry hub bridging RT atomic meters and on-demand off-RT FFT taps
//! to `klangd`'s binary `telemetry.sock` server.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use klang_dsp::{
    AtomicMeterSnapshot, AudioTapConsumer, DEFAULT_FFT_SIZE, DEFAULT_SPECTRUM_BINS,
    SpectrumAnalyzer,
};
use klang_protocol::{MeterRecord, NodeId, TelemetryFrame};

const MIN_FFT_RECOMPUTE_INTERVAL: Duration = Duration::from_millis(8);

struct FftState {
    analyzer: SpectrumAnalyzer,
    scratch_samples: Vec<f32>,
    cached_fft: Vec<f32>,
    last_fft_at: Option<Instant>,
}

impl FftState {
    fn new(sample_rate_hz: f32) -> Self {
        Self {
            analyzer: SpectrumAnalyzer::new(
                DEFAULT_FFT_SIZE,
                sample_rate_hz,
                DEFAULT_SPECTRUM_BINS,
            ),
            scratch_samples: Vec::with_capacity(DEFAULT_FFT_SIZE),
            cached_fft: Vec::with_capacity(DEFAULT_SPECTRUM_BINS),
            last_fft_at: None,
        }
    }
}

struct TelemetryNodeEntry {
    meter: Arc<AtomicMeterSnapshot>,
    tap: AudioTapConsumer,
    sample_rate_hz: f32,
    /// Allocated lazily only while an FFT subscriber is inspecting this node.
    fft: Option<FftState>,
}

#[derive(Default)]
struct HubInner {
    nodes: BTreeMap<NodeId, TelemetryNodeEntry>,
    /// Subscriber ref-counts tracked independently of node lifecycle so early/late
    /// subscribe and node recreation never desync tap enablement.
    fft_counts: BTreeMap<NodeId, usize>,
}

/// Thread-safe hub collecting wait-free Peak/RMS/GR meters and on-demand off-RT FFT bins
/// for all active Klang virtual nodes.
#[derive(Default)]
pub struct TelemetryHub {
    inner: Mutex<HubInner>,
}

impl std::fmt::Debug for TelemetryHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.inner.lock().map_or(0, |g| g.nodes.len());
        f.debug_struct("TelemetryHub")
            .field("registered_nodes", &count)
            .finish_non_exhaustive()
    }
}

impl TelemetryHub {
    /// Creates an empty [`TelemetryHub`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a Klang virtual node's wait-free meter snapshot and audio tap consumer.
    pub fn register_node(
        &self,
        node_id: NodeId,
        meter: Arc<AtomicMeterSnapshot>,
        tap: AudioTapConsumer,
        sample_rate_hz: f32,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.fft_counts.get(&node_id).copied().unwrap_or(0) > 0 {
                tap.enable();
            }
            guard.nodes.insert(
                node_id,
                TelemetryNodeEntry {
                    meter,
                    tap,
                    sample_rate_hz,
                    fft: None,
                },
            );
        }
    }

    /// Updates the FFT analyzer sample rate for an already-registered node.
    pub fn update_sample_rate(&self, node_id: NodeId, sample_rate_hz: f32) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.nodes.get_mut(&node_id)
        {
            entry.sample_rate_hz = sample_rate_hz;
            if entry.fft.is_some() {
                entry.fft = Some(FftState::new(sample_rate_hz));
            }
        }
    }

    /// Unregisters a destroyed Klang virtual node, disabling its tap.
    pub fn unregister_node(&self, node_id: NodeId) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.nodes.remove(&node_id)
        {
            entry.tap.disable();
        }
    }

    /// Increments the FFT subscriber count for `node_id` and enables RT sample tapping.
    pub fn acquire_fft(&self, node_id: NodeId) {
        if let Ok(mut guard) = self.inner.lock() {
            let count = guard.fft_counts.entry(node_id).or_insert(0);
            *count = count.saturating_add(1);
            if let Some(entry) = guard.nodes.get(&node_id) {
                entry.tap.enable();
            }
        }
    }

    /// Decrements the FFT subscriber count for `node_id` and disables RT tapping when zero.
    pub fn release_fft(&self, node_id: NodeId) {
        if let Ok(mut guard) = self.inner.lock() {
            let remaining = if let Some(count) = guard.fft_counts.get_mut(&node_id) {
                *count = count.saturating_sub(1);
                *count
            } else {
                0
            };
            if remaining == 0 {
                guard.fft_counts.remove(&node_id);
                if let Some(entry) = guard.nodes.get_mut(&node_id) {
                    entry.tap.disable();
                    entry.fft = None;
                }
            }
        }
    }

    /// Samples all wait-free meter readings and, when `fft_node_id` is `Some`, returns
    /// cached or freshly computed log-spaced off-RT FFT magnitudes for that node.
    pub fn sample_frame(&self, seq: u32, fft_node_id: Option<NodeId>) -> TelemetryFrame {
        let mut meters = Vec::new();
        let mut fft_bins = Vec::new();

        if let Ok(mut guard) = self.inner.lock() {
            meters.reserve(guard.nodes.len());
            for (&node_id, entry) in &guard.nodes {
                let reading = entry.meter.load();
                meters.push(MeterRecord {
                    node_id,
                    peak_l_db: reading.peak_l_db,
                    peak_r_db: reading.peak_r_db,
                    rms_l_db: reading.rms_l_db,
                    rms_r_db: reading.rms_r_db,
                    gr_db: reading.gr_db,
                });
            }

            if let Some(target_id) = fft_node_id
                && let Some(entry) = guard.nodes.get_mut(&target_id)
            {
                let sr = entry.sample_rate_hz;
                let fft = entry.fft.get_or_insert_with(|| FftState::new(sr));
                let now = Instant::now();
                let should_recompute = fft.last_fft_at.is_none_or(|last| {
                    now.saturating_duration_since(last) >= MIN_FFT_RECOMPUTE_INTERVAL
                });
                if should_recompute {
                    fft.scratch_samples.clear();
                    let drained = entry.tap.drain_into(&mut fft.scratch_samples);
                    if drained > 0 {
                        fft.analyzer.push_samples(&fft.scratch_samples);
                    } else {
                        // Advance rolling FFT window with silence when audio stops so bars decay
                        // cleanly to the noise floor instead of freezing on stale spectra.
                        fft.scratch_samples.resize(DEFAULT_FFT_SIZE / 4, 0.0);
                        fft.analyzer.push_samples(&fft.scratch_samples);
                    }
                    fft.analyzer.compute_bins(&mut fft.cached_fft);
                    fft.last_fft_at = Some(now);
                }
                fft_bins.clone_from(&fft.cached_fft);
            }
        }

        TelemetryFrame {
            seq,
            meters,
            fft_bins,
        }
    }

    /// Returns the number of currently registered telemetry nodes.
    pub fn node_count(&self) -> usize {
        self.inner.lock().map_or(0, |g| g.nodes.len())
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use klang_dsp::{AudioBuffer, DEFAULT_SAMPLE_RATE_F32, DEFAULT_TAP_CAPACITY, audio_tap};

    use super::*;

    #[test]
    fn telemetry_hub_refcounts_early_and_late_fft_and_decays_on_silence() {
        let hub = TelemetryHub::new();
        let node = NodeId(42);

        // Early subscribe before node registration enables tap once registered.
        hub.acquire_fft(node);
        let meter = Arc::new(AtomicMeterSnapshot::new());
        let (mut tap_tx, tap_rx) = audio_tap(DEFAULT_TAP_CAPACITY);
        hub.register_node(node, Arc::clone(&meter), tap_rx, DEFAULT_SAMPLE_RATE_F32);
        assert_eq!(hub.node_count(), 1);

        // Push a 1 kHz sine into the tap.
        let mut l = [0.0_f32; 2048];
        let mut r = [0.0_f32; 2048];
        for i in 0..2048 {
            #[expect(
                clippy::as_conversions,
                clippy::cast_precision_loss,
                reason = "small test index"
            )]
            let s = (2.0 * PI * 1_000.0 * (i as f32) / DEFAULT_SAMPLE_RATE_F32).sin();
            l[i] = s;
            r[i] = s;
        }
        tap_tx.push_if_enabled(&AudioBuffer::new(&mut l, &mut r));

        let active = hub.sample_frame(1, Some(node));
        let active_peak = active
            .fft_bins
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            active_peak > -12.0,
            "expected active peak, got {active_peak}"
        );

        // Second subscriber keeps tap enabled after first releases.
        hub.acquire_fft(node);
        hub.release_fft(node);
        assert_eq!(hub.node_count(), 1);

        // Silence frames decay the FFT back toward floor.
        for seq in 2..8 {
            std::thread::sleep(MIN_FFT_RECOMPUTE_INTERVAL + Duration::from_millis(2));
            drop(hub.sample_frame(seq, Some(node)));
        }
        let silent = hub.sample_frame(9, Some(node));
        let silent_peak = silent
            .fft_bins
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            silent_peak < -100.0,
            "expected decayed silence, got {silent_peak}"
        );

        hub.release_fft(node);
        hub.unregister_node(node);
        assert_eq!(hub.node_count(), 0);
    }
}
