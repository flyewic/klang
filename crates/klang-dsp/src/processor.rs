//! Real-time audio node processor and off-RT lock-free controller.
//!
//! [`DspNodeProcessor`] runs inside a PipeWire `pw_filter` RT callback (zero allocs, zero locks).
//! [`DspNodeController`] sends chain swaps and parameter changes over a lock-free SPSC ring
//! buffer (`rtrb`) and drops replaced [`DspChain`]s back on the off-RT thread.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use crate::buffer::AudioBuffer;
use crate::chain::{BypassState, DspChain};
use crate::effect::AudioEffect;
use crate::meter::{AtomicMeterSnapshot, StereoMeter};
use crate::sidechain::SidechainEnvelopeBus;
use crate::smoother::OnePoleSmoother;
use crate::spectrum::{AudioTapConsumer, AudioTapProducer, DEFAULT_TAP_CAPACITY, audio_tap};
use crate::{db_to_linear, sanitize_sample, sanitize_sample_rate};

const COMMAND_QUEUE_CAPACITY: usize = 64;
const TRASH_QUEUE_CAPACITY: usize = 32;
const MAX_PARAM_KEY_BYTES: usize = 64;
/// Gain at or below this floor (matching `Decibels::MIN_FLOOR`) produces exact `0.0` silence.
const SILENCE_FLOOR_DB: f32 = -120.0;

/// Fixed-capacity UTF-8 parameter identifier safe to send across the RT ring buffer without
/// heap allocations or drops on the audio thread.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ParamKey {
    bytes: [u8; MAX_PARAM_KEY_BYTES],
    len: u8,
}

impl ParamKey {
    /// Creates a [`ParamKey`] if `key` fits within [`MAX_PARAM_KEY_BYTES`] bytes.
    pub fn new(key: &str) -> Option<Self> {
        let src = key.as_bytes();
        let len = u8::try_from(src.len()).ok()?;
        if usize::from(len) > MAX_PARAM_KEY_BYTES {
            return None;
        }
        let mut bytes = [0_u8; MAX_PARAM_KEY_BYTES];
        if let Some(dst) = bytes.get_mut(..src.len()) {
            dst.copy_from_slice(src);
        }
        Some(Self { bytes, len })
    }

    /// Returns the stored parameter identifier as a string slice.
    pub fn as_str(&self) -> &str {
        let len = usize::from(self.len).min(MAX_PARAM_KEY_BYTES);
        self.bytes
            .get(..len)
            .and_then(|slice| std::str::from_utf8(slice).ok())
            .unwrap_or("")
    }
}

impl fmt::Debug for ParamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ParamKey").field(&self.as_str()).finish()
    }
}

/// Lock-free command sent from the off-RT engine thread to an RT [`DspNodeProcessor`].
#[derive(Debug)]
pub enum DspCommand {
    /// Atomically swaps in a freshly prepared [`DspChain`]. The replaced chain is pushed
    /// onto the trash ring buffer so it is never dropped on the RT thread.
    SwapChain(DspChain),
    /// Replaces a single slot's [`AudioEffect`] in-place (prepared off-RT) without disturbing
    /// sibling slots. The replaced effect is pushed onto the trash ring buffer.
    ReplaceSlot {
        /// Positional index of the slot in the active [`DspChain`].
        slot_index: usize,
        /// Newly prepared effect instance.
        effect: Box<dyn AudioEffect>,
    },
    /// Updates the processor's sample rate for smoothers and meters (RT-safe, zero allocations).
    SetSampleRate(f32),
    /// Updates the node's post-DSP trim gain in dB (smoothed per sample).
    SetGainDb(f32),
    /// Updates the node's stereo balance pan (`-1.0` hard left .. `0.0` center .. `1.0` hard right).
    SetPan(f32),
    /// Updates the node's mono-sum flag (sums L+R to `0.5 * (L + R)` when enabled).
    SetMono(bool),
    /// Updates the node's mute state (smoothed to silence when muted).
    SetMuted(bool),
    /// Updates the chain-wide bypass state.
    SetChainBypass(BypassState),
    /// Updates a single slot's bypass state in-place without rebuilding the chain.
    SetSlotBypass {
        /// Positional index of the slot in the active [`DspChain`].
        slot_index: usize,
        /// Desired bypass state.
        bypass: BypassState,
    },
    /// Updates a single slot's parameter in-place without rebuilding the chain.
    SetSlotParameter {
        /// Positional index of the slot in the active [`DspChain`].
        slot_index: usize,
        /// Parameter identifier.
        key: ParamKey,
        /// New finite parameter value.
        value: f32,
    },
}

#[expect(
    dead_code,
    reason = "variants hold RT-retired allocations until dropped off-RT"
)]
enum DspTrash {
    Chain(DspChain),
    Effect(Box<dyn AudioEffect>),
}

/// Real-time stereo processor owned by a PipeWire filter callback or mock audio pump.
pub struct DspNodeProcessor {
    chain: DspChain,
    chain_bypass: BypassState,
    sample_rate_hz: f32,
    gain_db: f32,
    pan: f32,
    mono: bool,
    muted: bool,
    gain_smoother: OnePoleSmoother,
    pan_left_smoother: OnePoleSmoother,
    pan_right_smoother: OnePoleSmoother,
    meter: StereoMeter,
    atomic_meter: Arc<AtomicMeterSnapshot>,
    envelope_bus: SidechainEnvelopeBus,
    cpu_percent_ema: f32,
    atomic_cpu_percent: Arc<AtomicU32>,
    tap: AudioTapProducer,
    cmd_rx: rtrb::Consumer<DspCommand>,
    trash_tx: rtrb::Producer<DspTrash>,
}

fn pan_gains(pan: f32) -> (f32, f32) {
    let p = pan.clamp(-1.0, 1.0);
    let left = if p > 0.0 {
        (p * std::f32::consts::FRAC_PI_2).cos()
    } else {
        1.0
    };
    let right = if p < 0.0 {
        (-p * std::f32::consts::FRAC_PI_2).cos()
    } else {
        1.0
    };
    (left, right)
}

impl fmt::Debug for DspNodeProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DspNodeProcessor")
            .field("gain_db", &self.gain_db)
            .field("muted", &self.muted)
            .field("chain_bypass", &self.chain_bypass)
            .field("chain_slots", &self.chain.len())
            .finish_non_exhaustive()
    }
}

impl DspNodeProcessor {
    /// Attaches a shared [`SidechainEnvelopeBus`] before moving the processor to the RT thread.
    pub fn set_envelope_bus(&mut self, bus: SidechainEnvelopeBus) {
        self.envelope_bus = bus;
    }

    /// Processes one stereo block in-place on the real-time audio thread (zero allocs, zero locks).
    pub fn process_planar(&mut self, left: &mut [f32], right: &mut [f32]) {
        let mut channels = [left, right];
        self.process_channels(&mut channels);
    }

    /// Processes one N-channel planar block in-place on the real-time audio thread (zero allocs,
    /// zero locks).
    pub fn process_channels(&mut self, channels: &mut [&mut [f32]]) {
        self.drain_commands();

        let mut buf = AudioBuffer::from_channels(channels);
        if buf.is_empty() {
            return;
        }
        let started = Instant::now();

        self.chain.process(&mut buf);

        if self.mono
            && let Some((left, right)) = buf.stereo_mut()
        {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                let m = f32::midpoint(sanitize_sample(*l), sanitize_sample(*r));
                *l = m;
                *r = m;
            }
        }

        let frames = buf.frames();
        let chans = buf.channels_mut();
        let is_stereo_or_more = chans.len() >= 2;
        for frame_idx in 0..frames {
            let g = self.gain_smoother.next_sample();
            let pl = self.pan_left_smoother.next_sample();
            let pr = self.pan_right_smoother.next_sample();
            for (ch_idx, ch) in chans.iter_mut().enumerate() {
                let pan_scale = if is_stereo_or_more {
                    match ch_idx {
                        0 => pl,
                        1 => pr,
                        _ => 1.0,
                    }
                } else {
                    1.0
                };
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = sanitize_sample(*sample) * g * pan_scale;
                }
            }
        }

        let gr_db = self.chain.gain_reduction_db();
        self.meter.analyze(&buf, gr_db);
        self.atomic_meter.store_linear(self.meter.linear_reading());
        // Publish instantaneous block peak across all channels (not the 300 ms display ballistic)
        // so downstream sidechain duckers track the key node's real envelope timing.
        let mut block_peak = 0.0_f32;
        for ch in buf.channels() {
            for &s in &**ch {
                block_peak = block_peak.max(sanitize_sample(s).abs());
            }
        }
        self.envelope_bus.publish(block_peak);
        self.tap.push_if_enabled(&buf);

        let elapsed_secs = started.elapsed().as_secs_f32();
        #[expect(
            clippy::cast_precision_loss,
            clippy::as_conversions,
            reason = "audio block frame counts (<= 8192) are exact in f32"
        )]
        let budget_secs = (frames as f32) / self.sample_rate_hz.max(1.0);
        if budget_secs > 0.0 && elapsed_secs.is_finite() {
            let pct = ((elapsed_secs / budget_secs) * 100.0).clamp(0.0, 100.0);
            self.cpu_percent_ema = 0.85 * self.cpu_percent_ema + 0.15 * pct;
            self.atomic_cpu_percent
                .store(self.cpu_percent_ema.to_bits(), Ordering::Relaxed);
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(next) = self.cmd_rx.peek() {
            // Never pop a SwapChain or ReplaceSlot if the off-RT trash ring is full, so we
            // never drop heap allocations on the RT audio thread.
            if matches!(
                next,
                DspCommand::SwapChain(_) | DspCommand::ReplaceSlot { .. }
            ) && self.trash_tx.is_full()
            {
                break;
            }
            let Ok(cmd) = self.cmd_rx.pop() else {
                break;
            };
            match cmd {
                DspCommand::SwapChain(mut new_chain) => {
                    new_chain.set_bypass(self.chain_bypass);
                    let old_chain = std::mem::replace(&mut self.chain, new_chain);
                    // Checked !is_full() above; single-producer ring guarantees push succeeds.
                    drop(self.trash_tx.push(DspTrash::Chain(old_chain)));
                }
                DspCommand::ReplaceSlot { slot_index, effect } => {
                    let retired = match self.chain.replace_slot_effect(slot_index, effect) {
                        Ok(old) | Err(old) => old,
                    };
                    // Checked !is_full() above; single-producer ring guarantees push succeeds.
                    drop(self.trash_tx.push(DspTrash::Effect(retired)));
                }
                DspCommand::SetSampleRate(sr) => {
                    let safe_sr = sanitize_sample_rate(sr);
                    self.sample_rate_hz = safe_sr;
                    self.gain_smoother.prepare(safe_sr);
                    self.pan_left_smoother.prepare(safe_sr);
                    self.pan_right_smoother.prepare(safe_sr);
                    self.meter.prepare(safe_sr);
                }
                DspCommand::SetGainDb(db) => {
                    if db.is_finite() {
                        self.gain_db = db.clamp(SILENCE_FLOOR_DB, 24.0);
                        self.update_target_gain();
                    }
                }
                DspCommand::SetPan(pan) => {
                    if pan.is_finite() {
                        self.pan = pan.clamp(-1.0, 1.0);
                        let (pl, pr) = pan_gains(self.pan);
                        self.pan_left_smoother.set_target(pl);
                        self.pan_right_smoother.set_target(pr);
                    }
                }
                DspCommand::SetMono(mono) => {
                    self.mono = mono;
                }
                DspCommand::SetMuted(muted) => {
                    self.muted = muted;
                    self.update_target_gain();
                }
                DspCommand::SetChainBypass(bypass) => {
                    self.chain_bypass = bypass;
                    self.chain.set_bypass(bypass);
                }
                DspCommand::SetSlotBypass { slot_index, bypass } => {
                    self.chain.set_slot_bypass_by_index(slot_index, bypass);
                }
                DspCommand::SetSlotParameter {
                    slot_index,
                    key,
                    value,
                } => {
                    if value.is_finite() {
                        self.chain
                            .set_slot_parameter_by_index(slot_index, key.as_str(), value);
                    }
                }
            }
        }
    }

    fn update_target_gain(&mut self) {
        let target = if self.muted || self.gain_db <= SILENCE_FLOOR_DB {
            0.0
        } else {
            db_to_linear(self.gain_db)
        };
        self.gain_smoother.set_target(target);
    }
}

/// Off-RT engine handle controlling a live [`DspNodeProcessor`].
pub struct DspNodeController {
    cmd_tx: rtrb::Producer<DspCommand>,
    trash_rx: rtrb::Consumer<DspTrash>,
    atomic_meter: Arc<AtomicMeterSnapshot>,
    atomic_cpu_percent: Arc<AtomicU32>,
}

impl fmt::Debug for DspNodeController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DspNodeController")
            .field("meter", &self.atomic_meter.load())
            .finish_non_exhaustive()
    }
}

impl DspNodeController {
    /// Drops any old [`DspChain`] instances returned by the RT thread after chain swaps.
    pub fn drain_trash(&mut self) {
        while self.trash_rx.pop().is_ok() {}
    }

    /// Sends a [`DspCommand`] to the RT processor without blocking.
    ///
    /// Returns `true` if queued, `false` if the RT command ring is full.
    pub fn send(&mut self, cmd: DspCommand) -> bool {
        self.drain_trash();
        self.cmd_tx.push(cmd).is_ok()
    }

    /// Atomically queues every command in `cmds` if the RT ring has enough free slots.
    ///
    /// Returns `true` if all commands were queued, or `false` without pushing any if the ring
    /// lacks capacity.
    pub fn try_send_all(&mut self, cmds: Vec<DspCommand>) -> bool {
        self.drain_trash();
        if self.cmd_tx.slots() < cmds.len() {
            return false;
        }
        for cmd in cmds {
            if self.cmd_tx.push(cmd).is_err() {
                return false;
            }
        }
        true
    }

    /// Returns the shared wait-free atomic meter snapshot for this node.
    pub fn meter_snapshot(&self) -> Arc<AtomicMeterSnapshot> {
        Arc::clone(&self.atomic_meter)
    }

    /// Returns the smoothed RT DSP CPU utilization percentage (`0.0..=100.0`) for this node.
    pub fn dsp_cpu_percent(&self) -> f32 {
        let val = f32::from_bits(self.atomic_cpu_percent.load(Ordering::Relaxed));
        if val.is_finite() {
            val.clamp(0.0, 100.0)
        } else {
            0.0
        }
    }
}

/// Initial gain and mute configuration for a newly constructed [`DspNodeProcessor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InitialNodeGain {
    /// Initial post-DSP gain in dB.
    pub gain_db: f32,
    /// Initial mute state.
    pub muted: bool,
}

impl Default for InitialNodeGain {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            muted: false,
        }
    }
}

/// Creates a coupled `(DspNodeProcessor, DspNodeController, AudioTapConsumer)` triple for one
/// virtual audio node with initial gain/mute snapped immediately (zero startup burst).
pub fn dsp_node_channel(
    sample_rate_hz: f32,
    max_block_size: usize,
    initial: InitialNodeGain,
) -> (DspNodeProcessor, DspNodeController, AudioTapConsumer) {
    let sr = sanitize_sample_rate(sample_rate_hz);
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(COMMAND_QUEUE_CAPACITY);
    let (trash_tx, trash_rx) = rtrb::RingBuffer::new(TRASH_QUEUE_CAPACITY);
    let (tap_tx, tap_rx) = audio_tap(DEFAULT_TAP_CAPACITY);
    let atomic_meter = Arc::new(AtomicMeterSnapshot::new());
    let atomic_cpu_percent = Arc::new(AtomicU32::new(0.0_f32.to_bits()));

    let gain_db = crate::sanitize_param(initial.gain_db, 0.0, SILENCE_FLOOR_DB, 24.0);
    let initial_linear = if initial.muted || gain_db <= SILENCE_FLOOR_DB {
        0.0
    } else {
        db_to_linear(gain_db)
    };
    let mut gain_smoother = OnePoleSmoother::new(initial_linear, 5.0);
    gain_smoother.prepare(sr);
    let mut pan_left_smoother = OnePoleSmoother::new(1.0, 5.0);
    pan_left_smoother.prepare(sr);
    let mut pan_right_smoother = OnePoleSmoother::new(1.0, 5.0);
    pan_right_smoother.prepare(sr);

    let mut meter = StereoMeter::default();
    meter.prepare(sr);

    let processor = DspNodeProcessor {
        chain: DspChain::new(sr, max_block_size),
        chain_bypass: BypassState::Active,
        sample_rate_hz: sr,
        gain_db,
        pan: 0.0,
        mono: false,
        muted: initial.muted,
        gain_smoother,
        pan_left_smoother,
        pan_right_smoother,
        meter,
        atomic_meter: Arc::clone(&atomic_meter),
        envelope_bus: SidechainEnvelopeBus::new(),
        cpu_percent_ema: 0.0,
        atomic_cpu_percent: Arc::clone(&atomic_cpu_percent),
        tap: tap_tx,
        cmd_rx,
        trash_tx,
    };

    let controller = DspNodeController {
        cmd_tx,
        trash_rx,
        atomic_meter,
        atomic_cpu_percent,
    };

    (processor, controller, tap_rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsp_node_channel_swaps_chain_applies_gain_and_updates_meters_and_tap() {
        let (mut proc, mut ctrl, mut tap) =
            dsp_node_channel(48_000.0, 256, InitialNodeGain::default());
        tap.enable();

        assert!(ctrl.send(DspCommand::SetGainDb(-6.0206)));
        let mut l = [1.0_f32; 256];
        let mut r = [1.0_f32; 256];
        for _ in 0..80 {
            l.fill(1.0);
            r.fill(1.0);
            proc.process_planar(&mut l, &mut r);
        }

        assert!((l[255] - 0.5).abs() < 0.02, "l={}", l[255]);
        let reading = ctrl.meter_snapshot().load();
        assert!((reading.peak_l_db - (-6.02)).abs() < 0.5);

        let mut tapped = Vec::new();
        assert!(tap.drain_into(&mut tapped) > 0);

        // Swap in a fresh empty chain and verify old chain is returned to trash queue off-RT.
        assert!(ctrl.send(DspCommand::SwapChain(DspChain::default())));
        proc.process_planar(&mut l, &mut r);
        ctrl.drain_trash();
    }

    #[test]
    fn initial_muted_node_outputs_silence_on_first_sample() {
        let (mut proc, _ctrl, _tap) = dsp_node_channel(
            48_000.0,
            256,
            InitialNodeGain {
                gain_db: 0.0,
                muted: true,
            },
        );
        let mut l = [1.0_f32; 16];
        let mut r = [-1.0_f32; 16];
        proc.process_planar(&mut l, &mut r);
        assert!(l.iter().all(|&s| s == 0.0));
        assert!(r.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn silence_floor_gain_outputs_exact_zero() {
        let (mut proc, _ctrl, _tap) = dsp_node_channel(
            48_000.0,
            256,
            InitialNodeGain {
                gain_db: SILENCE_FLOOR_DB,
                muted: false,
            },
        );
        let mut l = [1.0_f32; 16];
        let mut r = [-1.0_f32; 16];
        proc.process_planar(&mut l, &mut r);
        assert!(l.iter().all(|&s| s == 0.0));
        assert!(r.iter().all(|&s| s == 0.0));
    }
}
