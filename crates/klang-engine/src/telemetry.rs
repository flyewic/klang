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
    tap: Arc<Mutex<AudioTapConsumer>>,
    sample_rate_hz: f32,
    /// Allocated lazily only while an FFT subscriber is inspecting this node.
    fft: Option<Arc<Mutex<FftState>>>,
}

#[derive(Default)]
struct HubInner {
    nodes: BTreeMap<NodeId, TelemetryNodeEntry>,
    /// Subscriber ref-counts tracked independently of node lifecycle so early/late
    /// subscribe and node recreation never desync tap enablement.
    fft_counts: BTreeMap<NodeId, usize>,
    /// Coalesces meter readings for callers sharing one frame sequence/tick.
    meter_cache_seq: Option<u32>,
    meter_cache: Vec<MeterRecord>,
}

/// One globally-sampled telemetry tick containing all meters plus cached FFT bins for every
/// node with an active FFT subscriber.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TelemetrySample {
    /// Per-node stereo meter readings.
    pub meters: Vec<MeterRecord>,
    /// Log-spaced FFT magnitudes keyed by node ID.
    pub fft: BTreeMap<NodeId, Vec<f32>>,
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
        let tap = Arc::new(Mutex::new(tap));
        let enable = if let Ok(mut guard) = self.inner.lock() {
            guard.meter_cache_seq = None;
            let enable = guard.fft_counts.get(&node_id).copied().unwrap_or(0) > 0;
            guard.nodes.insert(
                node_id,
                TelemetryNodeEntry {
                    meter,
                    tap: Arc::clone(&tap),
                    sample_rate_hz,
                    fft: None,
                },
            );
            enable
        } else {
            false
        };
        if enable && let Ok(guard) = tap.lock() {
            guard.enable();
        }
    }

    /// Updates the FFT analyzer sample rate for an already-registered node.
    pub fn update_sample_rate(&self, node_id: NodeId, sample_rate_hz: f32) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.nodes.get_mut(&node_id)
        {
            entry.sample_rate_hz = sample_rate_hz;
            if entry.fft.is_some() {
                entry.fft = Some(Arc::new(Mutex::new(FftState::new(sample_rate_hz))));
            }
        }
    }

    /// Unregisters a destroyed Klang virtual node, disabling its tap.
    pub fn unregister_node(&self, node_id: NodeId) {
        let removed = if let Ok(mut guard) = self.inner.lock() {
            guard.meter_cache_seq = None;
            guard.nodes.remove(&node_id)
        } else {
            None
        };
        if let Some(entry) = removed
            && let Ok(guard) = entry.tap.lock()
        {
            guard.disable();
        }
    }

    /// Increments the FFT subscriber count for `node_id` and enables RT sample tapping.
    pub fn acquire_fft(&self, node_id: NodeId) {
        let tap = if let Ok(mut guard) = self.inner.lock() {
            let count = guard.fft_counts.entry(node_id).or_insert(0);
            *count = count.saturating_add(1);
            guard
                .nodes
                .get(&node_id)
                .map(|entry| Arc::clone(&entry.tap))
        } else {
            None
        };
        if let Some(tap) = tap
            && let Ok(guard) = tap.lock()
        {
            guard.enable();
        }
    }

    /// Decrements the FFT subscriber count for `node_id` and disables RT tapping when zero.
    pub fn release_fft(&self, node_id: NodeId) {
        let tap = if let Ok(mut guard) = self.inner.lock() {
            let remaining = if let Some(count) = guard.fft_counts.get_mut(&node_id) {
                *count = count.saturating_sub(1);
                *count
            } else {
                0
            };
            if remaining == 0 {
                guard.fft_counts.remove(&node_id);
                guard.nodes.get_mut(&node_id).map(|entry| {
                    entry.fft = None;
                    Arc::clone(&entry.tap)
                })
            } else {
                None
            }
        } else {
            None
        };
        if let Some(tap) = tap
            && let Ok(guard) = tap.lock()
        {
            guard.disable();
        }
    }

    fn sample_meters_locked(guard: &mut HubInner, seq: u32) -> Vec<MeterRecord> {
        if guard.meter_cache_seq == Some(seq) {
            return guard.meter_cache.clone();
        }
        let mut meters = Vec::with_capacity(guard.nodes.len());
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
        guard.meter_cache_seq = Some(seq);
        guard.meter_cache.clone_from(&meters);
        meters
    }

    fn fft_context(
        entry: &mut TelemetryNodeEntry,
    ) -> (Arc<Mutex<FftState>>, Arc<Mutex<AudioTapConsumer>>) {
        let sample_rate_hz = entry.sample_rate_hz;
        let fft = if let Some(existing) = entry.fft.take() {
            entry.fft = Some(Arc::clone(&existing));
            existing
        } else {
            let created = Arc::new(Mutex::new(FftState::new(sample_rate_hz)));
            entry.fft = Some(Arc::clone(&created));
            created
        };
        (fft, Arc::clone(&entry.tap))
    }

    /// Samples all wait-free meter readings and, when `fft_node_id` is `Some`, returns
    /// cached or freshly computed log-spaced off-RT FFT magnitudes for that node.
    pub fn sample_frame(&self, seq: u32, fft_node_id: Option<NodeId>) -> TelemetryFrame {
        let now = Instant::now();
        let (meters, target) = match self.inner.lock() {
            Ok(mut guard) => {
                let meters = Self::sample_meters_locked(&mut guard, seq);
                let target = fft_node_id
                    .and_then(|target_id| guard.nodes.get_mut(&target_id).map(Self::fft_context));
                (meters, target)
            }
            Err(_) => (Vec::new(), None),
        };
        let fft_bins = match target {
            Some((fft, tap)) => sample_fft(&fft, &tap, now),
            None => Vec::new(),
        };
        TelemetryFrame {
            seq,
            meters,
            fft_bins,
        }
    }

    /// Samples one shared telemetry tick: meters are coalesced by `seq`, and FFT bins are
    /// computed outside the hub mutex for every node that currently has an FFT subscriber.
    pub fn sample_tick(&self, seq: u32) -> TelemetrySample {
        let now = Instant::now();
        let (meters, contexts) = match self.inner.lock() {
            Ok(mut guard) => {
                let meters = Self::sample_meters_locked(&mut guard, seq);
                let active_fft_nodes: Vec<NodeId> = guard
                    .fft_counts
                    .iter()
                    .filter_map(|(&node_id, &count)| (count > 0).then_some(node_id))
                    .collect();
                let mut contexts = Vec::with_capacity(active_fft_nodes.len());
                for node_id in active_fft_nodes {
                    if let Some(entry) = guard.nodes.get_mut(&node_id) {
                        contexts.push((node_id, Self::fft_context(entry)));
                    }
                }
                (meters, contexts)
            }
            Err(_) => (Vec::new(), Vec::new()),
        };
        let mut fft = BTreeMap::new();
        for (node_id, (fft_state, tap)) in contexts {
            fft.insert(node_id, sample_fft(&fft_state, &tap, now));
        }
        TelemetrySample { meters, fft }
    }

    /// Returns the number of currently registered telemetry nodes.
    pub fn node_count(&self) -> usize {
        self.inner.lock().map_or(0, |g| g.nodes.len())
    }
}

fn sample_fft(fft: &Mutex<FftState>, tap: &Mutex<AudioTapConsumer>, now: Instant) -> Vec<f32> {
    let mut fft_state = match fft.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let should_recompute = fft_state
        .last_fft_at
        .is_none_or(|last| now.saturating_duration_since(last) >= MIN_FFT_RECOMPUTE_INTERVAL);
    if should_recompute {
        fft_state.scratch_samples.clear();
        let drained = match tap.lock() {
            Ok(mut tap_guard) => tap_guard.drain_into(&mut fft_state.scratch_samples),
            Err(poisoned) => {
                let mut tap_guard = poisoned.into_inner();
                tap_guard.drain_into(&mut fft_state.scratch_samples)
            }
        };
        if drained == 0 {
            // Advance rolling FFT window with silence when audio stops so bars decay
            // cleanly to the noise floor instead of freezing on stale spectra.
            fft_state.scratch_samples.resize(DEFAULT_FFT_SIZE / 4, 0.0);
        }
        let FftState {
            analyzer,
            scratch_samples,
            cached_fft,
            last_fft_at,
        } = &mut *fft_state;
        analyzer.push_samples(scratch_samples);
        analyzer.compute_bins(cached_fft);
        *last_fft_at = Some(now);
    }
    fft_state.cached_fft.clone()
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use klang_dsp::{AudioBuffer, DEFAULT_SAMPLE_RATE_F32, DEFAULT_TAP_CAPACITY, audio_tap};

    use super::*;

    fn push_sine(tap_tx: &mut klang_dsp::AudioTapProducer, blocks: usize) {
        let mut l = [0.0_f32; 2048];
        let mut r = [0.0_f32; 2048];
        let mut phase = 0_usize;
        for _ in 0..blocks {
            for i in 0..2048 {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "small test index"
                )]
                let s = (2.0 * PI * 1_000.0 * (phase as f32) / DEFAULT_SAMPLE_RATE_F32).sin();
                l[i] = s;
                r[i] = s;
                phase += 1;
            }
            tap_tx.push_if_enabled(&AudioBuffer::new(&mut l, &mut r));
        }
    }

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
        push_sine(&mut tap_tx, 1);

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

    #[test]
    fn sample_tick_coalesces_meters_and_computes_shared_fft_per_active_node() {
        let hub = TelemetryHub::new();
        let node = NodeId(7);
        let meter = Arc::new(AtomicMeterSnapshot::new());
        meter.store(klang_dsp::MeterReading {
            peak_l_db: -3.0,
            peak_r_db: -4.0,
            rms_l_db: -12.0,
            rms_r_db: -13.0,
            gr_db: -1.5,
        });
        let (mut tap_tx, tap_rx) = audio_tap(DEFAULT_TAP_CAPACITY);
        hub.register_node(node, Arc::clone(&meter), tap_rx, DEFAULT_SAMPLE_RATE_F32);
        hub.acquire_fft(node);
        push_sine(&mut tap_tx, 1);

        let first = hub.sample_tick(1);
        assert_eq!(first.meters.len(), 1);
        let bins = first.fft.get(&node).expect("active FFT node sampled");
        let peak = bins.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(peak > -12.0, "expected active FFT peak, got {peak}");

        // A second sample for the same tick reuses the cached meters.
        let second = hub.sample_tick(1);
        assert_eq!(second.meters, first.meters);

        hub.release_fft(node);
        hub.unregister_node(node);
        assert_eq!(hub.node_count(), 0);
    }
}
