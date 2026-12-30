//! Bridges [`KlangEngine`] virtual node state to live RT [`DspNodeProcessor`] chains
//! attached to [`klang_pw::PipeWireBackend`] and [`crate::TelemetryHub`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use klang_dsp::{
    AudioEffect, BiquadKind, BypassState, DspChain, DspCommand, DspNodeController,
    DspNodeProcessor, ExternalPluginBridge, ExternalPluginFormat, ExternalPluginHost,
    ExternalPluginState, InitialNodeGain, ParamKey, SidechainEnvelopeBus, dsp_node_channel,
};
use klang_effects::{
    CompressorEffect, ConvolverEffect, CrossfeedEffect, CrossoverEffect, DeEsserEffect,
    EqBandConfig, EqChannelTarget, LimiterEffect, LoudnessEffect, MultibandCompressorEffect,
    NoiseGateEffect, NoiseSuppressionEffect, ParametricEqEffect, SidechainDuckerEffect,
    SignalGeneratorEffect, SignalKind, StereoToolsEffect,
};
use klang_protocol::{
    ClientSource, Decibels, DspEffectParams, DspSlot, EqChannel, EqFilterKind, EventNotification,
    EventTopic, NodeId, TestSignalKind, VirtualNodeKind,
};
use klang_pw::{AudioProcessor, GraphSnapshot, MediaClass, NodeId as PwNodeId, PortDirection};
use tracing::warn;

use super::{KlangEngine, convert::make_event};

/// Grace window during which PipeWire `Props` values matching Klang's own recent writes
/// are treated as late echoes rather than external edits (e.g. `wpctl` or media keys).
pub(crate) const PW_ECHO_WINDOW: Duration = Duration::from_millis(500);
/// Cap on remembered recent gain writes per virtual sink.
const MAX_RECENT_PW_GAINS: usize = 32;

/// Thin adapter exposing [`DspNodeProcessor`] behind `klang_pw::AudioProcessor` without
/// coupling `klang-pw` to `klang-dsp`.
pub(super) struct PwDspAdapter {
    pub(super) inner: DspNodeProcessor,
    /// Block size the node's first chain was prepared for. Chains are never prepared for
    /// fewer frames later (`dsp_block_frames` only grows), so chunks of this size always fit.
    pub(super) max_block_frames: usize,
}

impl PwDspAdapter {
    pub(super) const fn new(inner: DspNodeProcessor, max_block_frames: usize) -> Self {
        Self {
            inner,
            max_block_frames,
        }
    }
}

impl AudioProcessor for PwDspAdapter {
    fn process_planar(&mut self, channels: &mut [&mut [f32]]) {
        self.inner.process_channels(channels);
    }

    fn max_block_frames(&self) -> usize {
        self.max_block_frames
    }
}

/// Cached last-synced state per virtual node so we only rebuild and swap `DspChain`s
/// when the node's DSP slots or bypass state actually changed.
#[derive(Debug)]
pub(super) struct ManagedNodeDsp {
    controller: DspNodeController,
    last_slots: Vec<DspSlot>,
    last_sample_rate_hz: f32,
    last_gain_db: f32,
    last_pan: f32,
    last_mono: bool,
    last_muted: bool,
    last_pw_gain_db: f32,
    last_pw_muted: bool,
    /// Recent gain values Klang wrote to PipeWire (and the pre-write graph value) that may
    /// still arrive as stale or late `Props` echoes during fast writes such as MIDI fader sweeps.
    recent_pw_gains: VecDeque<(f32, Instant)>,
    /// Deadline until which the opposite mute state in PipeWire is treated as a stale echo of a
    /// mute toggle Klang just wrote.
    pending_pw_mute_until: Option<Instant>,
}

impl ManagedNodeDsp {
    fn record_recent_pw_gain(&mut self, gain_db: f32, now: Instant) {
        self.recent_pw_gains
            .retain(|&(prev, _)| (prev - gain_db).abs() > 1e-4);
        if self.recent_pw_gains.len() >= MAX_RECENT_PW_GAINS {
            self.recent_pw_gains.pop_front();
        }
        self.recent_pw_gains.push_back((gain_db, now));
    }

    fn prune_recent_pw_gains(&mut self, now: Instant) {
        while let Some(&(_, ts)) = self.recent_pw_gains.front() {
            if now.saturating_duration_since(ts) > PW_ECHO_WINDOW {
                self.recent_pw_gains.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Passive input-only telemetry tap attached to a hardware sink or source without Device FX.
#[derive(Debug)]
pub(super) struct PassiveTapDsp {
    controller: DspNodeController,
    last_sample_rate_hz: f32,
}

/// Device FX processor attached to a hardware sink or source.
#[derive(Debug)]
pub(super) struct DeviceDsp {
    pub(super) device_id: NodeId,
    pub(super) channels: usize,
    controller: DspNodeController,
    last_slots: Vec<DspSlot>,
    last_sample_rate_hz: f32,
}

fn sidechain_bus_for(
    buses: &mut HashMap<String, SidechainEnvelopeBus>,
    target: &str,
) -> SidechainEnvelopeBus {
    buses.entry(target.to_owned()).or_default().clone()
}

/// Constructs an RT-ready [`DspChain`] from protocol [`DspSlot`] definitions.
pub(super) fn build_dsp_chain(
    slots: &[DspSlot],
    plugin_host: &dyn ExternalPluginHost,
    sidechain_buses: &mut HashMap<String, SidechainEnvelopeBus>,
    sample_rate_hz: f32,
    max_block_size: usize,
) -> DspChain {
    let safe_rate = klang_dsp::sanitize_sample_rate(sample_rate_hz);
    let safe_block = max_block_size.max(1);
    let mut chain = DspChain::new(safe_rate, safe_block);

    for slot in slots {
        let effect = instantiate_effect(
            &slot.effect,
            plugin_host,
            sidechain_buses,
            safe_rate,
            safe_block,
        );
        match chain.push(slot.slot_id.clone(), effect) {
            Ok(()) => {
                if slot.bypassed {
                    chain.set_slot_bypass(&slot.slot_id, BypassState::Bypassed);
                }
            }
            Err(err) => {
                warn!(slot_id = %slot.slot_id, error = %err, "skipping duplicate DSP slot");
            }
        }
    }

    chain
}

/// Applies slot and sample-rate changes to a live [`DspNodeController`], preferring lock-free
/// in-place parameter/bypass updates and single-slot replacements over full chain rebuilds so
/// unchanged slots (e.g. external plugins, RNNoise, convolvers) stay loaded.
///
/// Returns `true` if the sample rate changed and was pushed to the RT thread.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper syncing a single node's chain, rate, and sidechain bus bindings"
)]
fn sync_chain_slots(
    controller: &mut DspNodeController,
    last_slots: &mut Vec<DspSlot>,
    last_sample_rate_hz: &mut f32,
    target_slots: &[DspSlot],
    plugin_host: &dyn ExternalPluginHost,
    sidechain_buses: &mut HashMap<String, SidechainEnvelopeBus>,
    sample_rate_hz: f32,
    max_block_size: usize,
) -> bool {
    let rate_changed = (*last_sample_rate_hz - sample_rate_hz).abs() > 1e-3;
    if rate_changed {
        let chain = build_dsp_chain(
            target_slots,
            plugin_host,
            sidechain_buses,
            sample_rate_hz,
            max_block_size,
        );
        let cmds = vec![
            DspCommand::SetSampleRate(sample_rate_hz),
            DspCommand::SwapChain(chain),
        ];
        if controller.try_send_all(cmds) {
            *last_sample_rate_hz = sample_rate_hz;
            last_slots.clear();
            last_slots.extend_from_slice(target_slots);
            return true;
        }
        return false;
    }
    if *last_slots == target_slots {
        return false;
    }
    if let Some(cmds) = plan_in_place_slot_updates(
        last_slots,
        target_slots,
        plugin_host,
        sidechain_buses,
        sample_rate_hz,
        max_block_size,
    ) && controller.try_send_all(cmds)
    {
        last_slots.clone_from_slice(target_slots);
        return false;
    }
    let chain = build_dsp_chain(
        target_slots,
        plugin_host,
        sidechain_buses,
        sample_rate_hz,
        max_block_size,
    );
    if controller.send(DspCommand::SwapChain(chain)) {
        last_slots.clear();
        last_slots.extend_from_slice(target_slots);
    }
    false
}

fn push_param_if_changed(
    cmds: &mut Vec<DspCommand>,
    slot_index: usize,
    name: &str,
    prev: f32,
    next: f32,
) -> Option<()> {
    if prev.to_bits() != next.to_bits() {
        let key = ParamKey::new(name)?;
        cmds.push(DspCommand::SetSlotParameter {
            slot_index,
            key,
            value: next,
        });
    }
    Some(())
}

/// Attempts to encode a single slot's parameter delta as lock-free `SetSlotParameter` commands.
/// Returns `None` if the slot requires a `ReplaceSlot` (e.g. effect type changed or EQ band
/// count/filter kind changed).
#[expect(
    clippy::too_many_lines,
    reason = "dispatches in-place parameter deltas across all built-in and external DSP effect variants"
)]
fn plan_slot_param_updates(
    slot_index: usize,
    prev: &DspEffectParams,
    next: &DspEffectParams,
    cmds: &mut Vec<DspCommand>,
) -> Option<()> {
    match (prev, next) {
        (
            DspEffectParams::ParametricEq {
                preamp_db: old_pre,
                bands: old_bands,
            },
            DspEffectParams::ParametricEq {
                preamp_db: new_pre,
                bands: new_bands,
            },
        ) if old_bands.len() == new_bands.len()
            && old_bands
                .iter()
                .zip(new_bands.iter())
                .all(|(a, b)| a.kind == b.kind && a.channel == b.channel) =>
        {
            push_param_if_changed(cmds, slot_index, "preamp_db", old_pre.get(), new_pre.get())?;
            for (band_idx, (old_b, new_b)) in old_bands.iter().zip(new_bands.iter()).enumerate() {
                push_param_if_changed(
                    cmds,
                    slot_index,
                    &format!("band.{band_idx}.freq_hz"),
                    old_b.freq_hz,
                    new_b.freq_hz,
                )?;
                push_param_if_changed(
                    cmds,
                    slot_index,
                    &format!("band.{band_idx}.gain_db"),
                    old_b.gain_db.get(),
                    new_b.gain_db.get(),
                )?;
                push_param_if_changed(
                    cmds,
                    slot_index,
                    &format!("band.{band_idx}.q"),
                    old_b.q,
                    new_b.q,
                )?;
                if old_b.enabled != new_b.enabled {
                    let key = ParamKey::new(&format!("band.{band_idx}.enabled"))?;
                    cmds.push(DspCommand::SetSlotParameter {
                        slot_index,
                        key,
                        value: if new_b.enabled { 1.0 } else { 0.0 },
                    });
                }
            }
            Some(())
        }
        (
            DspEffectParams::NoiseSuppression {
                vad_threshold: old_vad,
                mix: old_mix,
            },
            DspEffectParams::NoiseSuppression {
                vad_threshold: new_vad,
                mix: new_mix,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "vad_threshold", *old_vad, *new_vad)?;
            push_param_if_changed(cmds, slot_index, "mix", *old_mix, *new_mix)
        }
        (
            DspEffectParams::NoiseGate {
                threshold_db: old_thr,
                ratio: old_ratio,
                attack_ms: old_atk,
                hold_ms: old_hold,
                release_ms: old_rel,
            },
            DspEffectParams::NoiseGate {
                threshold_db: new_thr,
                ratio: new_ratio,
                attack_ms: new_atk,
                hold_ms: new_hold,
                release_ms: new_rel,
            },
        ) => {
            push_param_if_changed(
                cmds,
                slot_index,
                "threshold_db",
                old_thr.get(),
                new_thr.get(),
            )?;
            push_param_if_changed(cmds, slot_index, "ratio", *old_ratio, *new_ratio)?;
            push_param_if_changed(cmds, slot_index, "attack_ms", *old_atk, *new_atk)?;
            push_param_if_changed(cmds, slot_index, "hold_ms", *old_hold, *new_hold)?;
            push_param_if_changed(cmds, slot_index, "release_ms", *old_rel, *new_rel)
        }
        (
            DspEffectParams::Compressor {
                threshold_db: old_thr,
                ratio: old_ratio,
                knee_db: old_knee,
                attack_ms: old_atk,
                release_ms: old_rel,
                makeup_db: old_mk,
            },
            DspEffectParams::Compressor {
                threshold_db: new_thr,
                ratio: new_ratio,
                knee_db: new_knee,
                attack_ms: new_atk,
                release_ms: new_rel,
                makeup_db: new_mk,
            },
        ) => {
            push_param_if_changed(
                cmds,
                slot_index,
                "threshold_db",
                old_thr.get(),
                new_thr.get(),
            )?;
            push_param_if_changed(cmds, slot_index, "ratio", *old_ratio, *new_ratio)?;
            push_param_if_changed(cmds, slot_index, "knee_db", *old_knee, *new_knee)?;
            push_param_if_changed(cmds, slot_index, "attack_ms", *old_atk, *new_atk)?;
            push_param_if_changed(cmds, slot_index, "release_ms", *old_rel, *new_rel)?;
            push_param_if_changed(cmds, slot_index, "makeup_db", old_mk.get(), new_mk.get())
        }
        (
            DspEffectParams::Limiter {
                ceiling_db: old_ceil,
                release_ms: old_rel,
            },
            DspEffectParams::Limiter {
                ceiling_db: new_ceil,
                release_ms: new_rel,
            },
        ) => {
            push_param_if_changed(
                cmds,
                slot_index,
                "ceiling_db",
                old_ceil.get(),
                new_ceil.get(),
            )?;
            push_param_if_changed(cmds, slot_index, "release_ms", *old_rel, *new_rel)
        }
        (
            DspEffectParams::DeEsser {
                freq_hz: old_freq,
                threshold_db: old_thr,
                ratio: old_ratio,
                max_reduction_db: old_max,
            },
            DspEffectParams::DeEsser {
                freq_hz: new_freq,
                threshold_db: new_thr,
                ratio: new_ratio,
                max_reduction_db: new_max,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "freq_hz", *old_freq, *new_freq)?;
            push_param_if_changed(
                cmds,
                slot_index,
                "threshold_db",
                old_thr.get(),
                new_thr.get(),
            )?;
            push_param_if_changed(cmds, slot_index, "ratio", *old_ratio, *new_ratio)?;
            push_param_if_changed(cmds, slot_index, "max_reduction_db", *old_max, *new_max)
        }
        (
            DspEffectParams::Crossfeed {
                fcut_hz: old_fcut,
                feed_db: old_feed,
            },
            DspEffectParams::Crossfeed {
                fcut_hz: new_fcut,
                feed_db: new_feed,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "fcut_hz", *old_fcut, *new_fcut)?;
            push_param_if_changed(cmds, slot_index, "feed_db", *old_feed, *new_feed)
        }
        (
            DspEffectParams::StereoTools {
                width: old_w,
                swap_channels: old_swap,
                invert_left: old_inv_left,
                invert_right: old_inv_right,
            },
            DspEffectParams::StereoTools {
                width: new_w,
                swap_channels: new_swap,
                invert_left: new_inv_left,
                invert_right: new_inv_right,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "width", *old_w, *new_w)?;
            push_param_if_changed(
                cmds,
                slot_index,
                "swap_channels",
                if *old_swap { 1.0 } else { 0.0 },
                if *new_swap { 1.0 } else { 0.0 },
            )?;
            push_param_if_changed(
                cmds,
                slot_index,
                "invert_left",
                if *old_inv_left { 1.0 } else { 0.0 },
                if *new_inv_left { 1.0 } else { 0.0 },
            )?;
            push_param_if_changed(
                cmds,
                slot_index,
                "invert_right",
                if *old_inv_right { 1.0 } else { 0.0 },
                if *new_inv_right { 1.0 } else { 0.0 },
            )
        }
        (
            DspEffectParams::SignalGenerator {
                kind: old_sig,
                freq_hz: old_freq,
                level_db: old_lvl,
                channel: old_ch,
            },
            DspEffectParams::SignalGenerator {
                kind: new_sig,
                freq_hz: new_freq,
                level_db: new_lvl,
                channel: new_ch,
            },
        ) if old_sig == new_sig && old_ch == new_ch => {
            push_param_if_changed(cmds, slot_index, "freq_hz", *old_freq, *new_freq)?;
            push_param_if_changed(cmds, slot_index, "level_db", old_lvl.get(), new_lvl.get())
        }
        (
            DspEffectParams::Loudness {
                target_lufs: old_tgt,
                max_boost_db: old_max,
            },
            DspEffectParams::Loudness {
                target_lufs: new_tgt,
                max_boost_db: new_max,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "target_lufs", *old_tgt, *new_tgt)?;
            push_param_if_changed(cmds, slot_index, "max_boost_db", *old_max, *new_max)
        }
        (
            DspEffectParams::MultibandCompressor {
                low_crossover_hz: old_lo,
                high_crossover_hz: old_hi,
                threshold_db: old_thr,
                ratio: old_ratio,
                makeup_db: old_mk,
            },
            DspEffectParams::MultibandCompressor {
                low_crossover_hz: new_lo,
                high_crossover_hz: new_hi,
                threshold_db: new_thr,
                ratio: new_ratio,
                makeup_db: new_mk,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "low_crossover_hz", *old_lo, *new_lo)?;
            push_param_if_changed(cmds, slot_index, "high_crossover_hz", *old_hi, *new_hi)?;
            push_param_if_changed(
                cmds,
                slot_index,
                "threshold_db",
                old_thr.get(),
                new_thr.get(),
            )?;
            push_param_if_changed(cmds, slot_index, "ratio", *old_ratio, *new_ratio)?;
            push_param_if_changed(cmds, slot_index, "makeup_db", old_mk.get(), new_mk.get())
        }
        (
            DspEffectParams::Convolver {
                ir_path: old_path,
                gain_db: old_gain,
                mix: old_mix,
            },
            DspEffectParams::Convolver {
                ir_path: new_path,
                gain_db: new_gain,
                mix: new_mix,
            },
        ) if old_path == new_path => {
            push_param_if_changed(cmds, slot_index, "gain_db", old_gain.get(), new_gain.get())?;
            push_param_if_changed(cmds, slot_index, "mix", *old_mix, *new_mix)
        }
        (
            DspEffectParams::SidechainDucker {
                key_target: old_key,
                threshold_db: old_thr,
                reduction_db: old_duck,
                attack_ms: old_atk,
                release_ms: old_rel,
            },
            DspEffectParams::SidechainDucker {
                key_target: new_key,
                threshold_db: new_thr,
                reduction_db: new_duck,
                attack_ms: new_atk,
                release_ms: new_rel,
            },
        ) if old_key == new_key => {
            push_param_if_changed(
                cmds,
                slot_index,
                "threshold_db",
                old_thr.get(),
                new_thr.get(),
            )?;
            push_param_if_changed(
                cmds,
                slot_index,
                "reduction_db",
                old_duck.get(),
                new_duck.get(),
            )?;
            push_param_if_changed(cmds, slot_index, "attack_ms", *old_atk, *new_atk)?;
            push_param_if_changed(cmds, slot_index, "release_ms", *old_rel, *new_rel)
        }
        (
            DspEffectParams::Crossover {
                crossover_hz: old_freq,
                low_gain_db: old_lo,
                high_gain_db: old_hi,
                invert_high: old_inv,
            },
            DspEffectParams::Crossover {
                crossover_hz: new_freq,
                low_gain_db: new_lo,
                high_gain_db: new_hi,
                invert_high: new_inv,
            },
        ) => {
            push_param_if_changed(cmds, slot_index, "crossover_hz", *old_freq, *new_freq)?;
            push_param_if_changed(cmds, slot_index, "low_gain_db", old_lo.get(), new_lo.get())?;
            push_param_if_changed(cmds, slot_index, "high_gain_db", old_hi.get(), new_hi.get())?;
            push_param_if_changed(
                cmds,
                slot_index,
                "invert_high",
                if *old_inv { 1.0 } else { 0.0 },
                if *new_inv { 1.0 } else { 0.0 },
            )
        }
        (
            DspEffectParams::External {
                plugin_id: old_id,
                format: old_fmt,
                parameters: old_params,
                state_blob_b64: old_blob,
            },
            DspEffectParams::External {
                plugin_id: new_id,
                format: new_fmt,
                parameters: new_params,
                state_blob_b64: new_blob,
            },
        ) if old_id == new_id && old_fmt == new_fmt && old_blob == new_blob => {
            if old_params.keys().any(|k| !new_params.contains_key(k)) {
                return None;
            }
            for (param_id, &val) in new_params {
                if old_params.get(param_id).copied() == Some(val) {
                    continue;
                }
                let key = ParamKey::new(param_id)?;
                cmds.push(DspCommand::SetSlotParameter {
                    slot_index,
                    key,
                    value: val,
                });
            }
            Some(())
        }
        _ => None,
    }
}

/// Computes in-place RT commands when `old` and `new` have identical slot count and IDs:
/// - bypass flags -> `SetSlotBypass`
/// - scalar built-in / external params -> `SetSlotParameter`
/// - structural single-slot changes -> `ReplaceSlot` (sibling slots stay untouched)
fn plan_in_place_slot_updates(
    old: &[DspSlot],
    new: &[DspSlot],
    plugin_host: &dyn ExternalPluginHost,
    sidechain_buses: &mut HashMap<String, SidechainEnvelopeBus>,
    sample_rate_hz: f32,
    max_block_size: usize,
) -> Option<Vec<DspCommand>> {
    if old.len() != new.len() {
        return None;
    }
    let safe_rate = klang_dsp::sanitize_sample_rate(sample_rate_hz);
    let safe_block = max_block_size.max(1);
    let mut cmds = Vec::new();
    for (slot_index, (prev, next)) in old.iter().zip(new.iter()).enumerate() {
        if prev.slot_id != next.slot_id {
            return None;
        }
        if prev.bypassed != next.bypassed {
            let bypass = if next.bypassed {
                BypassState::Bypassed
            } else {
                BypassState::Active
            };
            cmds.push(DspCommand::SetSlotBypass { slot_index, bypass });
        }
        if prev.effect == next.effect {
            continue;
        }
        let start_len = cmds.len();
        if plan_slot_param_updates(slot_index, &prev.effect, &next.effect, &mut cmds).is_none() {
            cmds.truncate(start_len);
            let mut effect = instantiate_effect(
                &next.effect,
                plugin_host,
                sidechain_buses,
                safe_rate,
                safe_block,
            );
            effect.prepare(safe_rate, safe_block);
            cmds.push(DspCommand::ReplaceSlot { slot_index, effect });
        }
    }
    Some(cmds)
}

#[expect(
    clippy::too_many_lines,
    reason = "instantiates every built-in and external DspEffectParams variant"
)]
fn instantiate_effect(
    params: &DspEffectParams,
    plugin_host: &dyn ExternalPluginHost,
    sidechain_buses: &mut HashMap<String, SidechainEnvelopeBus>,
    sample_rate_hz: f32,
    max_block_size: usize,
) -> Box<dyn AudioEffect> {
    match params {
        DspEffectParams::ParametricEq { preamp_db, bands } => {
            let configs: Vec<EqBandConfig> = bands
                .iter()
                .map(|b| EqBandConfig {
                    enabled: b.enabled,
                    kind: match b.kind {
                        EqFilterKind::Peaking => BiquadKind::Peaking,
                        EqFilterKind::LowShelf => BiquadKind::LowShelf,
                        EqFilterKind::HighShelf => BiquadKind::HighShelf,
                        EqFilterKind::LowPass => BiquadKind::LowPass,
                        EqFilterKind::HighPass => BiquadKind::HighPass,
                        EqFilterKind::BandPass => BiquadKind::BandPass,
                        EqFilterKind::Notch => BiquadKind::Notch,
                    },
                    freq_hz: b.freq_hz,
                    gain_db: b.gain_db.get(),
                    q: b.q,
                    channel: match b.channel {
                        EqChannel::Both => EqChannelTarget::Both,
                        EqChannel::Left => EqChannelTarget::Left,
                        EqChannel::Right => EqChannelTarget::Right,
                    },
                })
                .collect();
            Box::new(ParametricEqEffect::new(preamp_db.get(), &configs))
        }
        DspEffectParams::NoiseSuppression { vad_threshold, mix } => {
            Box::new(NoiseSuppressionEffect::new(*vad_threshold, *mix))
        }
        DspEffectParams::NoiseGate {
            threshold_db,
            ratio,
            attack_ms,
            hold_ms,
            release_ms,
        } => Box::new(NoiseGateEffect::new(
            threshold_db.get(),
            *ratio,
            *attack_ms,
            *hold_ms,
            *release_ms,
        )),
        DspEffectParams::Compressor {
            threshold_db,
            ratio,
            knee_db,
            attack_ms,
            release_ms,
            makeup_db,
        } => Box::new(CompressorEffect::new(
            threshold_db.get(),
            *ratio,
            *knee_db,
            *attack_ms,
            *release_ms,
            makeup_db.get(),
        )),
        DspEffectParams::Limiter {
            ceiling_db,
            release_ms,
        } => Box::new(LimiterEffect::new(ceiling_db.get(), *release_ms)),
        DspEffectParams::DeEsser {
            freq_hz,
            threshold_db,
            ratio,
            max_reduction_db,
        } => Box::new(DeEsserEffect::new(
            *freq_hz,
            threshold_db.get(),
            *ratio,
            *max_reduction_db,
        )),
        DspEffectParams::Crossfeed { fcut_hz, feed_db } => {
            Box::new(CrossfeedEffect::new(*fcut_hz, *feed_db))
        }
        DspEffectParams::StereoTools {
            width,
            swap_channels,
            invert_left,
            invert_right,
        } => Box::new(StereoToolsEffect::new(
            *width,
            *swap_channels,
            *invert_left,
            *invert_right,
        )),
        DspEffectParams::SignalGenerator {
            kind,
            freq_hz,
            level_db,
            channel,
        } => {
            let sig_kind = match kind {
                TestSignalKind::PinkNoise => SignalKind::PinkNoise,
                TestSignalKind::WhiteNoise => SignalKind::WhiteNoise,
                TestSignalKind::Sine => SignalKind::Sine,
            };
            let ch = match channel {
                EqChannel::Both => EqChannelTarget::Both,
                EqChannel::Left => EqChannelTarget::Left,
                EqChannel::Right => EqChannelTarget::Right,
            };
            Box::new(SignalGeneratorEffect::new(
                sig_kind,
                *freq_hz,
                level_db.get(),
                ch,
            ))
        }
        DspEffectParams::Loudness {
            target_lufs,
            max_boost_db,
        } => Box::new(LoudnessEffect::new(*target_lufs, *max_boost_db)),
        DspEffectParams::MultibandCompressor {
            low_crossover_hz,
            high_crossover_hz,
            threshold_db,
            ratio,
            makeup_db,
        } => Box::new(MultibandCompressorEffect::new(
            *low_crossover_hz,
            *high_crossover_hz,
            threshold_db.get(),
            *ratio,
            makeup_db.get(),
        )),
        DspEffectParams::Convolver {
            ir_path,
            gain_db,
            mix,
        } => Box::new(ConvolverEffect::from_file(ir_path, gain_db.get(), *mix)),
        DspEffectParams::SidechainDucker {
            key_target,
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
        } => Box::new(SidechainDuckerEffect::new(
            Some(sidechain_bus_for(sidechain_buses, key_target)),
            threshold_db.get(),
            reduction_db.get(),
            *attack_ms,
            *release_ms,
        )),
        DspEffectParams::Crossover {
            crossover_hz,
            low_gain_db,
            high_gain_db,
            invert_high,
        } => Box::new(CrossoverEffect::new(
            *crossover_hz,
            low_gain_db.get(),
            high_gain_db.get(),
            *invert_high,
        )),
        DspEffectParams::External {
            plugin_id,
            format,
            parameters,
            state_blob_b64,
        } => {
            let ext_fmt = match format {
                klang_protocol::DspPluginFormat::Clap => ExternalPluginFormat::Clap,
                klang_protocol::DspPluginFormat::Lv2 => ExternalPluginFormat::Lv2,
            };
            let state = ExternalPluginState {
                plugin_id: plugin_id.clone(),
                format: ext_fmt,
                parameters: parameters.clone(),
                state_blob_b64: state_blob_b64.clone(),
            };
            match plugin_host.instantiate(&state, sample_rate_hz, max_block_size) {
                Ok(backend) => Box::new(ExternalPluginBridge::new(state, backend)),
                Err(err) => {
                    warn!(
                        plugin_id = %state.plugin_id,
                        error = %err,
                        "failed to instantiate external DSP plugin; falling back to passthrough"
                    );
                    Box::new(ExternalPluginBridge::passthrough(state))
                }
            }
        }
    }
}

impl KlangEngine {
    /// Sum of smoothed RT DSP CPU utilization across all active virtual nodes and device FX.
    pub(super) fn total_dsp_cpu_percent(&self) -> f32 {
        let virtual_sum: f32 = self
            .dsp_nodes
            .values()
            .map(|e| e.controller.dsp_cpu_percent())
            .sum();
        let device_sum: f32 = self
            .device_dsp
            .values()
            .map(|e| e.controller.dsp_cpu_percent())
            .sum();
        (virtual_sum + device_sum).clamp(0.0, 100.0)
    }

    /// Refreshes cached sample rate and quantum from an already-fetched graph snapshot.
    pub(super) fn refresh_dsp_frame_config_from(&mut self, snap: &GraphSnapshot) {
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "audio sample rates (<= 384_000) are exact in f32"
        )]
        let sample_rate_hz = snap.sample_rate as f32;
        let quantum_frames = usize::try_from(snap.quantum)
            .unwrap_or(klang_dsp::DEFAULT_MAX_BLOCK_SIZE)
            .max(64);
        self.dsp_sample_rate_hz = sample_rate_hz;
        self.dsp_block_frames = self.dsp_block_frames.max(quantum_frames);
    }

    /// Current cached sample rate and the block size to prepare DSP chains for (never shrinks).
    pub(super) const fn dsp_frame_config(&self) -> (f32, usize) {
        (self.dsp_sample_rate_hz, self.dsp_block_frames)
    }

    /// Reconciles attached inline DSP processors and [`crate::TelemetryHub`] entries with
    /// `self.state.virtual_nodes`.
    ///
    /// - Newly created virtual nodes receive a fresh `(DspNodeProcessor, DspNodeController)`
    ///   attached to PipeWire and registered in `self.telemetry`.
    /// - Removed virtual nodes are unregistered from `self.telemetry` and dropped.
    /// - Modified DSP chains, bypasses, gains, or mutes are pushed lock-free via `rtrb`.
    pub(super) fn sync_all_virtual_dsp(&mut self) -> Vec<EventNotification> {
        // A committed change may have fixed whatever made a device insert or send trim fail.
        self.failed_device_inserts.clear();
        self.failed_send_trims.clear();
        let snap = self.backend.snapshot().ok();
        self.sync_dsp_passes_with_snapshot(snap.as_ref())
    }

    /// Runs all DSP/send reconciliation passes against one shared snapshot. Falls back to
    /// per-pass snapshots only when the graph could not be read up front.
    pub(super) fn sync_dsp_passes_with_snapshot(
        &mut self,
        snap: Option<&GraphSnapshot>,
    ) -> Vec<EventNotification> {
        if let Some(snap) = snap {
            let events = self.sync_virtual_dsp_nodes_at_snapshot(Instant::now(), Some(snap));
            self.sync_device_dsp_with_snapshot(snap);
            self.sync_passive_taps_with_snapshot(snap);
            self.sync_virtual_sends_with_snapshot(snap);
            events
        } else {
            let events = self.sync_virtual_dsp_nodes();
            self.sync_device_dsp();
            self.sync_passive_taps();
            self.sync_virtual_sends();
            events
        }
    }

    /// Reconciles inline DSP processors for virtual nodes without clearing failed device insert
    /// backoff (used by both committed mutations and periodic reconciliation ticks).
    ///
    /// Returns any `EventTopic::Mixer` notifications emitted when external PipeWire `Props`
    /// volume/mute edits on virtual sinks are pulled back into engine state.
    pub(super) fn sync_virtual_dsp_nodes(&mut self) -> Vec<EventNotification> {
        self.sync_virtual_dsp_nodes_at(Instant::now())
    }

    pub(crate) fn sync_virtual_dsp_nodes_at(&mut self, now: Instant) -> Vec<EventNotification> {
        let live_snap = if self.backend.is_live() {
            self.backend.snapshot().ok()
        } else {
            None
        };
        self.sync_virtual_dsp_nodes_at_snapshot(now, live_snap.as_ref())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "reconciles virtual node DSP chains, sample rates, gain, pan, mono, and solo state"
    )]
    pub(super) fn sync_virtual_dsp_nodes_at_snapshot(
        &mut self,
        now: Instant,
        live_snap: Option<&GraphSnapshot>,
    ) -> Vec<EventNotification> {
        // Sinks always run fader/mute post-DSP inside DspNodeProcessor (on live PipeWire,
        // `monitor.channel-volumes = false` keeps the adapter at unity). Sources apply native
        // adapter volume post-DSP on live PipeWire, so only solo-mute runs inline on live sources.
        let is_live = self.backend.is_live();
        if let Some(snap) = live_snap {
            self.refresh_dsp_frame_config_from(snap);
        }
        let (sample_rate_hz, max_block_size) = self.dsp_frame_config();

        let active_ids: HashSet<NodeId> = self
            .state
            .virtual_nodes
            .iter()
            .filter_map(|n| n.node_id)
            .collect();

        // Unregister and drop controllers for destroyed virtual nodes.
        let removed_ids: Vec<NodeId> = self
            .dsp_nodes
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id))
            .collect();
        for id in removed_ids {
            self.dsp_nodes.remove(&id);
            self.telemetry.unregister_node(id);
        }

        // On live PipeWire, external tools (wpctl, media keys, pavucontrol) write PipeWire Props
        // on our virtual sinks. Since sink faders run post-DSP inside DspNodeProcessor with
        // `monitor.channel-volumes = false`, pull any external Props changes into engine state.
        let mut external_mixer_targets: Vec<String> = Vec::new();
        if is_live && let Some(snap) = live_snap {
            let max_gain = self.global.max_gain_db.min(Decibels::HARD_MAX_GAIN.get());
            for v in &mut self.state.virtual_nodes {
                if v.kind != VirtualNodeKind::Sink {
                    continue;
                }
                let Some(node_id) = v.node_id else {
                    continue;
                };
                let Some(entry) = self.dsp_nodes.get_mut(&node_id) else {
                    continue;
                };
                let Some(pw_node) = snap.node(PwNodeId(node_id.0)) else {
                    continue;
                };
                entry.prune_recent_pw_gains(now);
                let mut changed = false;
                if (v.gain_db.get() - entry.last_pw_gain_db).abs() <= 1e-4 {
                    if (pw_node.gain_db - entry.last_pw_gain_db).abs() <= 0.05 {
                        // PipeWire has caught up to our latest write.
                        entry.recent_pw_gains.clear();
                    } else if !entry
                        .recent_pw_gains
                        .iter()
                        .any(|&(db, _)| (pw_node.gain_db - db).abs() <= 0.05)
                    {
                        let clamped = pw_node.gain_db.clamp(Decibels::MIN_FLOOR.get(), max_gain);
                        if (clamped - v.gain_db.get()).abs() > 1e-4
                            && let Ok(db) = Decibels::new(clamped)
                        {
                            v.gain_db = db;
                            entry.last_pw_gain_db = clamped;
                            entry.recent_pw_gains.clear();
                            changed = true;
                        }
                    }
                } else {
                    // Klang just wrote a new gain. If PipeWire already reflects it and no earlier
                    // writes are still in flight, don't retain the old gain as an echo guard.
                    if (pw_node.gain_db - v.gain_db.get()).abs() <= 0.05
                        && entry.recent_pw_gains.is_empty()
                    {
                        entry.recent_pw_gains.clear();
                    } else {
                        entry.record_recent_pw_gain(entry.last_pw_gain_db, now);
                        entry.record_recent_pw_gain(pw_node.gain_db, now);
                        entry.record_recent_pw_gain(v.gain_db.get(), now);
                    }
                    entry.last_pw_gain_db = v.gain_db.get();
                }
                if v.muted == entry.last_pw_muted {
                    if pw_node.muted == entry.last_pw_muted {
                        entry.pending_pw_mute_until = None;
                    } else if entry.pending_pw_mute_until.is_none_or(|until| now >= until) {
                        v.muted = pw_node.muted;
                        entry.last_pw_muted = pw_node.muted;
                        entry.pending_pw_mute_until = None;
                        changed = true;
                    }
                } else {
                    let still_pending = entry.pending_pw_mute_until.is_some_and(|u| now < u);
                    entry.last_pw_muted = v.muted;
                    entry.pending_pw_mute_until =
                        (pw_node.muted != v.muted || still_pending).then(|| now + PW_ECHO_WINDOW);
                }
                if changed {
                    external_mixer_targets.push(v.id.clone());
                }
            }
        }

        let any_sink_solo = self
            .state
            .virtual_nodes
            .iter()
            .any(|n| n.kind == VirtualNodeKind::Sink && n.solo);
        let any_source_solo = self
            .state
            .virtual_nodes
            .iter()
            .any(|n| n.kind == VirtualNodeKind::Source && n.solo);

        // Keep virtual sinks reachable via sends from any soloed sink audible so soloing a bus
        // does not silence the downstream virtual bus it routes through.
        let mut solo_audible_sinks: HashSet<String> = HashSet::new();
        if any_sink_solo {
            let mut queue: Vec<String> = self
                .state
                .virtual_nodes
                .iter()
                .filter(|n| n.kind == VirtualNodeKind::Sink && n.solo)
                .map(|n| n.id.clone())
                .collect();
            while let Some(id) = queue.pop() {
                if !solo_audible_sinks.insert(id.clone()) {
                    continue;
                }
                if let Some(node) = self.state.virtual_nodes.iter().find(|n| n.id == id) {
                    for dest in node.sends.keys() {
                        if self
                            .state
                            .virtual_nodes
                            .iter()
                            .any(|n| n.kind == VirtualNodeKind::Sink && n.id == *dest)
                        {
                            queue.push(dest.clone());
                        }
                    }
                }
            }
        }

        let gain_ceiling = self.gain_ceiling();
        for v in &self.state.virtual_nodes {
            let Some(node_id) = v.node_id else {
                continue;
            };
            let apply_inline_gain = v.kind == VirtualNodeKind::Sink || !is_live;
            let solo_muted = match v.kind {
                VirtualNodeKind::Sink => any_sink_solo && !solo_audible_sinks.contains(&v.id),
                VirtualNodeKind::Source => any_source_solo && !v.solo,
            };
            let gain_db = if apply_inline_gain {
                v.gain_db.get().min(gain_ceiling)
            } else {
                0.0
            };
            let muted = if apply_inline_gain {
                v.muted || solo_muted
            } else {
                solo_muted
            };
            let pan = v.pan.get();
            let mono = v.mono;

            if let Some(entry) = self.dsp_nodes.get_mut(&node_id) {
                entry.controller.drain_trash();
                let rate_changed = sync_chain_slots(
                    &mut entry.controller,
                    &mut entry.last_slots,
                    &mut entry.last_sample_rate_hz,
                    &v.dsp_chain,
                    self.plugin_host.as_ref(),
                    &mut self.sidechain_buses,
                    sample_rate_hz,
                    max_block_size,
                );
                if rate_changed {
                    self.telemetry.update_sample_rate(node_id, sample_rate_hz);
                }
                if (entry.last_gain_db - gain_db).abs() > 1e-6
                    && entry.controller.send(DspCommand::SetGainDb(gain_db))
                {
                    entry.last_gain_db = gain_db;
                }
                if (entry.last_pan - pan).abs() > 1e-6
                    && entry.controller.send(DspCommand::SetPan(pan))
                {
                    entry.last_pan = pan;
                }
                if entry.last_mono != mono && entry.controller.send(DspCommand::SetMono(mono)) {
                    entry.last_mono = mono;
                }
                if entry.last_muted != muted && entry.controller.send(DspCommand::SetMuted(muted)) {
                    entry.last_muted = muted;
                }
            } else {
                let (mut proc, mut ctrl, tap) = dsp_node_channel(
                    sample_rate_hz,
                    max_block_size,
                    InitialNodeGain { gain_db, muted },
                );
                proc.set_envelope_bus(sidechain_bus_for(&mut self.sidechain_buses, &v.id));
                let chain = build_dsp_chain(
                    &v.dsp_chain,
                    self.plugin_host.as_ref(),
                    &mut self.sidechain_buses,
                    sample_rate_hz,
                    max_block_size,
                );
                let _ = ctrl.send(DspCommand::SwapChain(chain));
                if pan.abs() > 1e-6 {
                    let _ = ctrl.send(DspCommand::SetPan(pan));
                }
                if mono {
                    let _ = ctrl.send(DspCommand::SetMono(true));
                }

                let meter = ctrl.meter_snapshot();
                if let Err(err) = self.backend.attach_audio_processor(
                    PwNodeId(node_id.0),
                    Some(Box::new(PwDspAdapter {
                        inner: proc,
                        max_block_frames: max_block_size,
                    })),
                ) {
                    warn!(node = node_id.0, error = %err, "failed to attach inline DSP processor");
                    continue;
                }

                self.telemetry
                    .register_node(node_id, meter, tap, sample_rate_hz);
                let mut recent_pw_gains = VecDeque::new();
                let mut pending_pw_mute_until = None;
                if is_live && v.kind == VirtualNodeKind::Sink {
                    let pw_node = live_snap
                        .as_ref()
                        .and_then(|snap| snap.node(PwNodeId(node_id.0)));
                    let pw_gain = pw_node.map_or(0.0, |n| n.gain_db);
                    if (pw_gain - v.gain_db.get()).abs() > 0.05 {
                        recent_pw_gains.push_back((pw_gain, now));
                    }
                    let pw_muted = pw_node.is_some_and(|n| n.muted);
                    if pw_muted != v.muted {
                        pending_pw_mute_until = Some(now + PW_ECHO_WINDOW);
                    }
                }
                self.dsp_nodes.insert(
                    node_id,
                    ManagedNodeDsp {
                        controller: ctrl,
                        last_slots: v.dsp_chain.clone(),
                        last_sample_rate_hz: sample_rate_hz,
                        last_gain_db: gain_db,
                        last_pan: pan,
                        last_mono: mono,
                        last_muted: muted,
                        last_pw_gain_db: v.gain_db.get(),
                        last_pw_muted: v.muted,
                        recent_pw_gains,
                        pending_pw_mute_until,
                    },
                );
            }
        }

        if external_mixer_targets.is_empty() {
            Vec::new()
        } else {
            self.mark_profile_dirty();
            let rev = self.bump_revision();
            vec![make_event(
                rev,
                EventTopic::Mixer,
                ClientSource::Internal,
                serde_json::json!({
                    "action": "external_pw_volume",
                    "targets": external_mixer_targets,
                }),
            )]
        }
    }

    /// Reconciles device FX processors with `self.state.device_chains` and the devices
    /// currently present: attaches new chains, swaps edited ones lock-free, and removes
    /// processors whose chain was cleared or whose device disappeared or changed ID.
    fn device_sync_needed(&self) -> bool {
        !self.device_dsp.is_empty()
            || !self.state.device_chains.is_empty()
            || self
                .devices
                .devices
                .values()
                .any(|binding| !binding.dsp_chain.is_empty())
    }

    pub(super) fn sync_device_dsp(&mut self) {
        if !self.device_sync_needed() {
            return;
        }
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        self.sync_device_dsp_with_snapshot(&snap);
    }

    fn live_device_port_state(snap: &GraphSnapshot, name: &str) -> Option<(NodeId, usize, usize)> {
        let n = snap.node_by_name(name)?;
        let side = match n.media_class {
            MediaClass::AudioSink => PortDirection::Input,
            MediaClass::AudioSource => PortDirection::Output,
            MediaClass::VirtualSink
            | MediaClass::VirtualSource
            | MediaClass::StreamOutputAudio
            | MediaClass::StreamInputAudio => return None,
        };
        let registered_ports = snap
            .ports
            .iter()
            .filter(|p| p.node_id == n.id && p.direction == side)
            .count();
        let expected_channels = n.audio_channels.map_or(1, usize::from).max(1);
        Some((NodeId(n.id.0), registered_ports, expected_channels))
    }

    pub(super) fn sync_device_dsp_with_snapshot(&mut self, snap: &GraphSnapshot) {
        if !self.device_sync_needed() {
            return;
        }
        self.refresh_dsp_frame_config_from(snap);
        let effective = self.effective_device_chains(snap);

        let stale: Vec<String> = self
            .device_dsp
            .iter()
            .filter(|(name, entry)| {
                if !effective.contains_key(name.as_str()) {
                    return true;
                }
                match Self::live_device_port_state(snap, name) {
                    None => true,
                    Some((id, registered_ports, expected_channels)) => {
                        id != entry.device_id
                            || (registered_ports != entry.channels
                                && registered_ports >= expected_channels
                                && (1..=8).contains(&registered_ports))
                    }
                }
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            if let Some(entry) = self.device_dsp.remove(&name) {
                self.telemetry.unregister_node(entry.device_id);
                if let Err(err) = self
                    .backend
                    .attach_device_processor(PwNodeId(entry.device_id.0), None)
                {
                    warn!(device = %name, error = %err, "failed to remove device FX");
                }
            }
        }

        let pending: Vec<(String, NodeId, usize, usize)> = effective
            .keys()
            .filter_map(|name| {
                Self::live_device_port_state(snap, name).map(
                    |(id, registered_ports, expected_channels)| {
                        (name.clone(), id, registered_ports, expected_channels)
                    },
                )
            })
            .collect();
        if pending.is_empty() {
            return;
        }
        let (sample_rate_hz, max_block_size) = self.dsp_frame_config();
        for (name, device_id, registered_ports, expected_channels) in pending {
            let Some(slots) = effective.get(&name) else {
                continue;
            };
            if let Some(entry) = self.device_dsp.get_mut(&name) {
                entry.controller.drain_trash();
                let rate_changed = sync_chain_slots(
                    &mut entry.controller,
                    &mut entry.last_slots,
                    &mut entry.last_sample_rate_hz,
                    slots,
                    self.plugin_host.as_ref(),
                    &mut self.sidechain_buses,
                    sample_rate_hz,
                    max_block_size,
                );
                if rate_changed {
                    self.telemetry.update_sample_rate(device_id, sample_rate_hz);
                }
                continue;
            }
            if registered_ports < expected_channels {
                // PipeWire announces `ObjectType::Node` before its `ObjectType::Port` globals.
                // Skip without marking failed so the port-arrival wake retries cleanly.
                continue;
            }
            let key = (name, device_id);
            if self.failed_device_inserts.contains(&key) {
                continue;
            }
            let last_slots = slots.clone();
            if !self.attach_new_device_dsp(
                &key.0,
                device_id,
                registered_ports,
                &last_slots,
                sample_rate_hz,
                max_block_size,
            ) {
                self.failed_device_inserts.insert(key);
            }
        }
    }

    fn attach_new_device_dsp(
        &mut self,
        name: &str,
        device_id: NodeId,
        channels: usize,
        slots: &[DspSlot],
        sample_rate_hz: f32,
        max_block_size: usize,
    ) -> bool {
        let (mut proc, mut ctrl, tap) = dsp_node_channel(
            sample_rate_hz,
            max_block_size,
            InitialNodeGain {
                gain_db: 0.0,
                muted: false,
            },
        );
        proc.set_envelope_bus(sidechain_bus_for(&mut self.sidechain_buses, name));
        let chain = build_dsp_chain(
            slots,
            self.plugin_host.as_ref(),
            &mut self.sidechain_buses,
            sample_rate_hz,
            max_block_size,
        );
        let _ = ctrl.send(DspCommand::SwapChain(chain));
        let meter = ctrl.meter_snapshot();
        if let Err(err) = self.backend.attach_device_processor(
            PwNodeId(device_id.0),
            Some(Box::new(PwDspAdapter {
                inner: proc,
                max_block_frames: max_block_size,
            })),
        ) {
            warn!(device = %name, error = %err, "failed to attach device FX");
            return false;
        }
        self.telemetry
            .register_node(device_id, meter, tap, sample_rate_hz);
        self.device_dsp.insert(
            name.to_owned(),
            DeviceDsp {
                device_id,
                channels,
                controller: ctrl,
                last_slots: slots.to_vec(),
                last_sample_rate_hz: sample_rate_hz,
            },
        );
        true
    }

    /// Reconciles passive input-only telemetry taps on hardware sinks and sources that do not
    /// currently have a Device FX chain attached, so every hardware device publishes live meters
    /// and on-demand FFT without inserting into its audio path or adding latency.
    pub(super) fn sync_passive_taps(&mut self) {
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        self.sync_passive_taps_with_snapshot(&snap);
    }

    pub(super) fn sync_passive_taps_with_snapshot(&mut self, snap: &GraphSnapshot) {
        self.refresh_dsp_frame_config_from(snap);
        let device_fx_ids: HashSet<NodeId> =
            self.device_dsp.values().map(|d| d.device_id).collect();
        let wanted: HashMap<NodeId, String> = snap
            .nodes
            .iter()
            .filter(|n| {
                !n.klang_managed
                    && matches!(
                        n.media_class,
                        MediaClass::AudioSink | MediaClass::AudioSource
                    )
                    && !device_fx_ids.contains(&NodeId(n.id.0))
            })
            .map(|n| (NodeId(n.id.0), n.name.clone()))
            .collect();

        // Detach passive taps for hardware nodes that disappeared or now have Device FX.
        let stale: Vec<NodeId> = self
            .passive_taps
            .keys()
            .copied()
            .filter(|id| !wanted.contains_key(id))
            .collect();
        for id in stale {
            self.passive_taps.remove(&id);
            if !device_fx_ids.contains(&id) {
                self.telemetry.unregister_node(id);
            }
            drop(self.backend.attach_passive_tap(PwNodeId(id.0), None));
        }

        let (sample_rate_hz, max_block_size) = self.dsp_frame_config();
        for (id, node_name) in wanted {
            if let Some(entry) = self.passive_taps.get_mut(&id) {
                entry.controller.drain_trash();
                if (entry.last_sample_rate_hz - sample_rate_hz).abs() > 1e-3
                    && entry
                        .controller
                        .send(DspCommand::SetSampleRate(sample_rate_hz))
                {
                    entry.last_sample_rate_hz = sample_rate_hz;
                    self.telemetry.update_sample_rate(id, sample_rate_hz);
                }
                continue;
            }
            let (mut proc, ctrl, tap) = dsp_node_channel(
                sample_rate_hz,
                max_block_size,
                InitialNodeGain {
                    gain_db: 0.0,
                    muted: false,
                },
            );
            proc.set_envelope_bus(sidechain_bus_for(&mut self.sidechain_buses, &node_name));
            let meter = ctrl.meter_snapshot();
            if self
                .backend
                .attach_passive_tap(
                    PwNodeId(id.0),
                    Some(Box::new(PwDspAdapter {
                        inner: proc,
                        max_block_frames: max_block_size,
                    })),
                )
                .is_ok()
            {
                self.telemetry.register_node(id, meter, tap, sample_rate_hz);
                self.passive_taps.insert(
                    id,
                    PassiveTapDsp {
                        controller: ctrl,
                        last_sample_rate_hz: sample_rate_hz,
                    },
                );
            }
        }
    }
}
