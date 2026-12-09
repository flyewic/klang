//! Bridges [`KlangEngine`] virtual node state to live RT [`DspNodeProcessor`] chains
//! attached to [`klang_pw::PipeWireBackend`] and [`crate::TelemetryHub`].

use std::collections::HashSet;

use klang_dsp::{
    AudioEffect, BiquadKind, BypassState, DspChain, DspCommand, DspNodeController,
    DspNodeProcessor, InitialNodeGain, dsp_node_channel,
};
use klang_effects::{
    CompressorEffect, DeEsserEffect, EqBandConfig, LimiterEffect, NoiseGateEffect,
    NoiseSuppressionEffect, ParametricEqEffect,
};
use klang_protocol::{DspEffectParams, DspSlot, EqFilterKind, NodeId};
use klang_pw::{AudioProcessor, MediaClass, NodeId as PwNodeId};
use tracing::warn;

use super::KlangEngine;

/// Thin adapter exposing [`DspNodeProcessor`] behind `klang_pw::AudioProcessor` without
/// coupling `klang-pw` to `klang-dsp`.
struct PwDspAdapter {
    inner: DspNodeProcessor,
    /// Block size the node's first chain was prepared for. Chains are never prepared for
    /// fewer frames later (`dsp_block_frames` only grows), so chunks of this size always fit.
    max_block_frames: usize,
}

impl AudioProcessor for PwDspAdapter {
    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.inner.process_planar(left, right);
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
    last_gain_db: f32,
    last_muted: bool,
}

/// Device FX processor attached to a hardware sink or source.
#[derive(Debug)]
pub(super) struct DeviceDsp {
    pub(super) device_id: NodeId,
    controller: DspNodeController,
    last_slots: Vec<DspSlot>,
}

/// Constructs an RT-ready [`DspChain`] from protocol [`DspSlot`] definitions.
pub(super) fn build_dsp_chain(
    slots: &[DspSlot],
    sample_rate_hz: f32,
    max_block_size: usize,
) -> DspChain {
    let mut chain = DspChain::new(sample_rate_hz, max_block_size);

    for slot in slots {
        let effect = instantiate_effect(&slot.effect);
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

fn instantiate_effect(params: &DspEffectParams) -> Box<dyn AudioEffect> {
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
        DspEffectParams::External {
            plugin_id,
            format,
            parameters,
            state_blob_b64,
        } => {
            let ext_fmt = match format {
                klang_protocol::DspPluginFormat::Clap => klang_dsp::ExternalPluginFormat::Clap,
                klang_protocol::DspPluginFormat::Lv2 => klang_dsp::ExternalPluginFormat::Lv2,
            };
            Box::new(klang_dsp::ExternalPluginBridge::passthrough(
                klang_dsp::ExternalPluginState {
                    plugin_id: plugin_id.clone(),
                    format: ext_fmt,
                    parameters: parameters.clone(),
                    state_blob_b64: state_blob_b64.clone(),
                },
            ))
        }
    }
}

impl KlangEngine {
    /// Current sample rate and the block size to prepare DSP chains for (never shrinks).
    fn dsp_frame_config(&mut self) -> (f32, usize) {
        let (sample_rate_hz, quantum_frames) = self.backend.snapshot().map_or(
            (
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "DEFAULT_SAMPLE_RATE_HZ (48_000) is exact in f32"
                )]
                {
                    klang_dsp::DEFAULT_SAMPLE_RATE_HZ as f32
                },
                klang_dsp::DEFAULT_MAX_BLOCK_SIZE,
            ),
            |snap| {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "audio sample rates (<= 384_000) are exact in f32"
                )]
                let sr = snap.sample_rate as f32;
                let block = usize::try_from(snap.quantum)
                    .unwrap_or(klang_dsp::DEFAULT_MAX_BLOCK_SIZE)
                    .max(64);
                (sr, block)
            },
        );
        self.dsp_block_frames = self.dsp_block_frames.max(quantum_frames);
        (sample_rate_hz, self.dsp_block_frames)
    }

    /// Reconciles attached inline DSP processors and [`crate::TelemetryHub`] entries with
    /// `self.state.virtual_nodes`.
    ///
    /// - Newly created virtual nodes receive a fresh `(DspNodeProcessor, DspNodeController)`
    ///   attached to PipeWire and registered in `self.telemetry`.
    /// - Removed virtual nodes are unregistered from `self.telemetry` and dropped.
    /// - Modified DSP chains, bypasses, gains, or mutes are pushed lock-free via `rtrb`.
    pub(super) fn sync_all_virtual_dsp(&mut self) {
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

        // Attach or update active virtual nodes.
        // On live PipeWire, native node volume already applies gain/mute, so keep inline
        // post-DSP gain at unity to avoid doubling attenuation.
        let apply_inline_gain = !self.backend.is_live();
        for v in &self.state.virtual_nodes {
            let Some(node_id) = v.node_id else {
                continue;
            };
            let gain_db = if apply_inline_gain {
                v.gain_db.get()
            } else {
                0.0
            };
            let muted = apply_inline_gain && v.muted;

            if let Some(entry) = self.dsp_nodes.get_mut(&node_id) {
                entry.controller.drain_trash();
                if entry.last_slots != v.dsp_chain {
                    let chain = build_dsp_chain(&v.dsp_chain, sample_rate_hz, max_block_size);
                    if entry.controller.send(DspCommand::SwapChain(chain)) {
                        entry.last_slots.clone_from(&v.dsp_chain);
                    }
                }
                if (entry.last_gain_db - gain_db).abs() > 1e-6
                    && entry.controller.send(DspCommand::SetGainDb(gain_db))
                {
                    entry.last_gain_db = gain_db;
                }
                if entry.last_muted != muted && entry.controller.send(DspCommand::SetMuted(muted)) {
                    entry.last_muted = muted;
                }
            } else {
                let (proc, mut ctrl, tap) = dsp_node_channel(
                    sample_rate_hz,
                    max_block_size,
                    InitialNodeGain { gain_db, muted },
                );
                let chain = build_dsp_chain(&v.dsp_chain, sample_rate_hz, max_block_size);
                let _ = ctrl.send(DspCommand::SwapChain(chain));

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
                self.dsp_nodes.insert(
                    node_id,
                    ManagedNodeDsp {
                        controller: ctrl,
                        last_slots: v.dsp_chain.clone(),
                        last_gain_db: gain_db,
                        last_muted: muted,
                    },
                );
            }
        }

        // A committed change may have fixed whatever made a device insert fail.
        self.failed_device_inserts.clear();
        self.sync_device_dsp();
    }

    /// Reconciles device FX processors with `self.state.device_chains` and the devices
    /// currently present: attaches new chains, swaps edited ones lock-free, and removes
    /// processors whose chain was cleared or whose device disappeared or changed ID.
    pub(super) fn sync_device_dsp(&mut self) {
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        let live_device = |name: &str| {
            snap.node_by_name(name)
                .filter(|n| {
                    matches!(
                        n.media_class,
                        MediaClass::AudioSink | MediaClass::AudioSource
                    )
                })
                .map(|n| NodeId(n.id.0))
        };

        let stale: Vec<String> = self
            .device_dsp
            .iter()
            .filter(|(name, entry)| {
                !self.state.device_chains.contains_key(name.as_str())
                    || live_device(name) != Some(entry.device_id)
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

        let pending: Vec<(String, NodeId)> = self
            .state
            .device_chains
            .keys()
            .filter_map(|name| live_device(name).map(|id| (name.clone(), id)))
            .collect();
        if pending.is_empty() {
            return;
        }
        let (sample_rate_hz, max_block_size) = self.dsp_frame_config();
        for (name, device_id) in pending {
            let Some(slots) = self.state.device_chains.get(&name) else {
                continue;
            };
            if let Some(entry) = self.device_dsp.get_mut(&name) {
                entry.controller.drain_trash();
                if entry.last_slots != *slots {
                    let chain = build_dsp_chain(slots, sample_rate_hz, max_block_size);
                    if entry.controller.send(DspCommand::SwapChain(chain)) {
                        entry.last_slots.clone_from(slots);
                    }
                }
                continue;
            }
            let key = (name, device_id);
            if self.failed_device_inserts.contains(&key) {
                continue;
            }
            let (proc, mut ctrl, tap) = dsp_node_channel(
                sample_rate_hz,
                max_block_size,
                InitialNodeGain {
                    gain_db: 0.0,
                    muted: false,
                },
            );
            let chain = build_dsp_chain(slots, sample_rate_hz, max_block_size);
            let last_slots = slots.clone();
            let _ = ctrl.send(DspCommand::SwapChain(chain));
            let meter = ctrl.meter_snapshot();
            if let Err(err) = self.backend.attach_device_processor(
                PwNodeId(device_id.0),
                Some(Box::new(PwDspAdapter {
                    inner: proc,
                    max_block_frames: max_block_size,
                })),
            ) {
                warn!(device = %key.0, error = %err, "failed to attach device FX");
                self.failed_device_inserts.insert(key);
                continue;
            }
            self.telemetry
                .register_node(device_id, meter, tap, sample_rate_hz);
            self.device_dsp.insert(
                key.0,
                DeviceDsp {
                    device_id,
                    controller: ctrl,
                    last_slots,
                },
            );
        }
    }
}
