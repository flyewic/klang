//! Real-time safe cross-node sidechain ducker driven by [`SidechainEnvelopeBus`].
//!
//! Attenuates the current node's audio whenever a key node's published post-chain envelope
//! exceeds `threshold_db`, smoothly releasing back to 0 dB when the key node goes quiet or
//! suspends (stale cycle counter protection).

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectCategory, EffectDescriptor,
    EnvelopeFollower, ParameterDescriptor, ParameterUnit, SidechainEnvelopeBus, db_to_linear,
    linear_to_db, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

const PARAM_THRESHOLD_DB: ParameterDescriptor = ParameterDescriptor {
    id: "threshold_db",
    name: "Threshold",
    min: -60.0,
    max: 0.0,
    default: -24.0,
    unit: ParameterUnit::Decibels,
};

const PARAM_REDUCTION_DB: ParameterDescriptor = ParameterDescriptor {
    id: "reduction_db",
    name: "Reduction",
    min: -48.0,
    max: 0.0,
    default: -12.0,
    unit: ParameterUnit::Decibels,
};

const PARAM_ATTACK_MS: ParameterDescriptor = ParameterDescriptor {
    id: "attack_ms",
    name: "Attack",
    min: 1.0,
    max: 200.0,
    default: 10.0,
    unit: ParameterUnit::Milliseconds,
};

const PARAM_RELEASE_MS: ParameterDescriptor = ParameterDescriptor {
    id: "release_ms",
    name: "Release",
    min: 20.0,
    max: 2_000.0,
    default: 250.0,
    unit: ParameterUnit::Milliseconds,
};

const PARAMS: &[ParameterDescriptor] = &[
    PARAM_THRESHOLD_DB,
    PARAM_REDUCTION_DB,
    PARAM_ATTACK_MS,
    PARAM_RELEASE_MS,
];

/// Number of consecutive blocks with an unchanged key cycle counter before treating the key
/// node as suspended/silent so ducking releases cleanly instead of sticking.
const STALE_BLOCKS_LIMIT: u32 = 4;

/// Static descriptor for [`SidechainDuckerEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "sidechain_ducker",
    name: "Sidechain Ducker",
    category: EffectCategory::Dynamics,
    parameters: PARAMS,
};

/// Real-time safe cross-node sidechain ducker.
#[derive(Debug, Clone)]
pub struct SidechainDuckerEffect {
    key_bus: Option<SidechainEnvelopeBus>,
    threshold_db: f32,
    reduction_db: f32,
    attack_ms: f32,
    release_ms: f32,
    sample_rate_hz: f32,
    env: EnvelopeFollower,
    last_key_cycle: u32,
    stale_blocks: u32,
    last_gr_db: f32,
}

impl Default for SidechainDuckerEffect {
    fn default() -> Self {
        Self::new(
            None,
            PARAM_THRESHOLD_DB.default,
            PARAM_REDUCTION_DB.default,
            PARAM_ATTACK_MS.default,
            PARAM_RELEASE_MS.default,
        )
    }
}

impl SidechainDuckerEffect {
    /// Creates a sidechain ducker observing `key_bus` (or silent passthrough when `None`).
    pub fn new(
        key_bus: Option<SidechainEnvelopeBus>,
        threshold_db: f32,
        reduction_db: f32,
        attack_ms: f32,
        release_ms: f32,
    ) -> Self {
        let atk = sanitize_param(
            attack_ms,
            PARAM_ATTACK_MS.default,
            PARAM_ATTACK_MS.min,
            PARAM_ATTACK_MS.max,
        );
        let rel = sanitize_param(
            release_ms,
            PARAM_RELEASE_MS.default,
            PARAM_RELEASE_MS.min,
            PARAM_RELEASE_MS.max,
        );
        let mut fx = Self {
            key_bus,
            threshold_db: sanitize_param(
                threshold_db,
                PARAM_THRESHOLD_DB.default,
                PARAM_THRESHOLD_DB.min,
                PARAM_THRESHOLD_DB.max,
            ),
            reduction_db: sanitize_param(
                reduction_db,
                PARAM_REDUCTION_DB.default,
                PARAM_REDUCTION_DB.min,
                PARAM_REDUCTION_DB.max,
            ),
            attack_ms: atk,
            release_ms: rel,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            env: EnvelopeFollower::new(atk, rel, DEFAULT_SAMPLE_RATE_F32),
            last_key_cycle: 0,
            stale_blocks: STALE_BLOCKS_LIMIT,
            last_gr_db: 0.0,
        };
        fx.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        fx
    }

    fn read_key_level(&mut self) -> f32 {
        let Some(ref bus) = self.key_bus else {
            return 0.0;
        };
        let (peak, cycle) = bus.read();
        if cycle == self.last_key_cycle {
            self.stale_blocks = self.stale_blocks.saturating_add(1);
            if self.stale_blocks >= STALE_BLOCKS_LIMIT {
                return 0.0;
            }
        } else {
            self.last_key_cycle = cycle;
            self.stale_blocks = 0;
        }
        peak
    }
}

impl AudioEffect for SidechainDuckerEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.env
            .set_times(self.attack_ms, self.release_ms, self.sample_rate_hz);
    }

    fn reset(&mut self) {
        self.env.reset();
        self.stale_blocks = STALE_BLOCKS_LIMIT;
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let key_level = self.read_key_level();
        let target_gr_db = if linear_to_db(key_level) > self.threshold_db {
            self.reduction_db
        } else {
            0.0
        };
        // Smooth attenuation factor (0.0 = no ducking, 1.0 = full reduction_db) per sample.
        let duck_amount_target = if target_gr_db < 0.0 { 1.0 } else { 0.0 };
        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        let mut worst_gr_db = 0.0_f32;

        for frame_idx in 0..frames {
            let amt = self.env.process_sample(duck_amount_target).clamp(0.0, 1.0);
            let gr_db = self.reduction_db * amt;
            let gain = db_to_linear(gr_db);
            worst_gr_db = worst_gr_db.min(gr_db);
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = sanitize_sample(*sample) * gain;
                }
            }
        }

        self.env.flush_denormals();
        self.last_gr_db = worst_gr_db;
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "threshold_db" => {
                self.threshold_db = PARAM_THRESHOLD_DB.clamp(value);
                true
            }
            "reduction_db" => {
                self.reduction_db = PARAM_REDUCTION_DB.clamp(value);
                true
            }
            "attack_ms" => {
                self.attack_ms = PARAM_ATTACK_MS.clamp(value);
                self.env
                    .set_times(self.attack_ms, self.release_ms, self.sample_rate_hz);
                true
            }
            "release_ms" => {
                self.release_ms = PARAM_RELEASE_MS.clamp(value);
                self.env
                    .set_times(self.attack_ms, self.release_ms, self.sample_rate_hz);
                true
            }
            _ => false,
        }
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        match id {
            "threshold_db" => Some(self.threshold_db),
            "reduction_db" => Some(self.reduction_db),
            "attack_ms" => Some(self.attack_ms),
            "release_ms" => Some(self.release_ms),
            _ => None,
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }
}
