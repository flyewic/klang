//! Real-time safe cross-node sidechain ducker driven by [`SidechainEnvelopeBus`].
//!
//! Attenuates the current node's audio whenever a key node's published post-chain envelope
//! exceeds `threshold_db`, smoothly releasing back to 0 dB when the key node goes quiet or
//! suspends (stale cycle counter protection).

use klang_dsp::{
    AudioBuffer, AudioEffect, DEFAULT_SAMPLE_RATE_F32, EffectDescriptor, EnvelopeFollower,
    ParameterDescriptor, SidechainEnvelopeBus, db_to_linear, linear_to_db, sanitize_param,
    sanitize_sample, sanitize_sample_rate,
};

const PARAM_THRESHOLD_DB: ParameterDescriptor = klang_dsp::builtin::SIDECHAIN_DUCKER_THRESHOLD_DB;
const PARAM_REDUCTION_DB: ParameterDescriptor = klang_dsp::builtin::SIDECHAIN_DUCKER_REDUCTION_DB;
const PARAM_ATTACK_MS: ParameterDescriptor = klang_dsp::builtin::SIDECHAIN_DUCKER_ATTACK_MS;
const PARAM_RELEASE_MS: ParameterDescriptor = klang_dsp::builtin::SIDECHAIN_DUCKER_RELEASE_MS;

/// Static descriptor for [`SidechainDuckerEffect`].
pub const DESCRIPTOR: EffectDescriptor = klang_dsp::builtin::SIDECHAIN_DUCKER_DESCRIPTOR;

/// Elapsed audio duration without a new key cycle before the key node is treated as suspended.
const STALE_TIMEOUT_MS: f32 = 100.0;

/// Real-time safe cross-node sidechain ducker.
#[derive(Debug, Clone)]
pub struct SidechainDuckerEffect {
    key_bus: Option<SidechainEnvelopeBus>,
    threshold_db: f32,
    threshold_linear: f32,
    reduction_db: f32,
    reduction_linear: f32,
    attack_ms: f32,
    release_ms: f32,
    sample_rate_hz: f32,
    env: EnvelopeFollower,
    last_key_cycle: u32,
    stale_frames: usize,
    stale_limit_frames: usize,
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
            threshold_linear: 0.01,
            reduction_db: sanitize_param(
                reduction_db,
                PARAM_REDUCTION_DB.default,
                PARAM_REDUCTION_DB.min,
                PARAM_REDUCTION_DB.max,
            ),
            reduction_linear: 0.25,
            attack_ms: atk,
            release_ms: rel,
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            env: EnvelopeFollower::new(atk, rel, DEFAULT_SAMPLE_RATE_F32),
            last_key_cycle: 0,
            stale_frames: 0,
            stale_limit_frames: 0,
            last_gr_db: 0.0,
        };
        fx.update_dynamics();
        fx.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        fx.stale_frames = fx.stale_limit_frames;
        fx
    }

    fn update_dynamics(&mut self) {
        self.threshold_linear = db_to_linear(self.threshold_db);
        self.reduction_linear = db_to_linear(self.reduction_db);
    }

    fn read_key_level(&mut self, frames: usize) -> f32 {
        let Some(bus) = &self.key_bus else {
            return 0.0;
        };
        let (peak, cycle) = bus.read();
        if cycle == self.last_key_cycle {
            self.stale_frames = self.stale_frames.saturating_add(frames);
            if self.stale_frames >= self.stale_limit_frames {
                return 0.0;
            }
        } else {
            self.last_key_cycle = cycle;
            self.stale_frames = 0;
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
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "100 ms at a sanitized sample rate fits comfortably in usize"
        )]
        let limit = ((STALE_TIMEOUT_MS * 0.001) * self.sample_rate_hz)
            .round()
            .max(1.0) as usize;
        self.stale_limit_frames = limit;
        self.stale_frames = self.stale_frames.min(self.stale_limit_frames);
    }

    fn reset(&mut self) {
        self.env.reset();
        self.stale_frames = self.stale_limit_frames;
        self.last_gr_db = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        let frames = buffer.frames();
        let key_level = self.read_key_level(frames);
        // Smooth attenuation factor (0.0 = no ducking, 1.0 = full reduction_db) per sample.
        let duck_amount_target = if key_level > self.threshold_linear {
            1.0
        } else {
            0.0
        };
        let reduction_linear = self.reduction_linear;
        let reduction_span = reduction_linear - 1.0;
        let chans = buffer.channels_mut();
        let mut max_amount = 0.0_f32;

        for frame_idx in 0..frames {
            let amt = self.env.process_sample(duck_amount_target).clamp(0.0, 1.0);
            max_amount = max_amount.max(amt);
            let gain = 1.0 + reduction_span * amt;
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = sanitize_sample(*sample) * gain;
                }
            }
        }

        self.env.flush_denormals();
        let min_gain = (1.0 + reduction_span * max_amount).max(0.0);
        self.last_gr_db = linear_to_db(min_gain).clamp(self.reduction_db, 0.0);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        match id {
            "threshold_db" => {
                self.threshold_db = PARAM_THRESHOLD_DB.clamp(value);
                self.update_dynamics();
                true
            }
            "reduction_db" => {
                self.reduction_db = PARAM_REDUCTION_DB.clamp(value);
                self.update_dynamics();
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
