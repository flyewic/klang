//! AutoEQ-compatible multi-band Parametric EQ implementing [`AudioEffect`].

use klang_dsp::{
    AudioBuffer, AudioEffect, BiquadCoeffs, BiquadFilter, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
    EffectCategory, EffectDescriptor, OnePoleSmoother, ParameterDescriptor, ParameterUnit,
    db_to_linear, sanitize_param, sanitize_sample, sanitize_sample_rate,
};

/// Maximum number of pre-allocated biquad filter bands per [`ParametricEqEffect`].
pub const MAX_EQ_BANDS: usize = 32;

const PARAM_PREAMP_DB: ParameterDescriptor = ParameterDescriptor {
    id: "preamp_db",
    name: "Preamp",
    min: -24.0,
    max: 24.0,
    default: 0.0,
    unit: ParameterUnit::Decibels,
};

const PARAMETERS: &[ParameterDescriptor] = &[PARAM_PREAMP_DB];

/// Static descriptor for [`ParametricEqEffect`].
pub const DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "parametric_eq",
    name: "Parametric EQ",
    category: EffectCategory::Eq,
    parameters: PARAMETERS,
};

/// Channel routing target for an individual Parametric EQ band.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EqChannelTarget {
    /// Apply the band to both left and right channels (stereo linked).
    #[default]
    Both,
    /// Apply the band to the left channel only.
    Left,
    /// Apply the band to the right channel only.
    Right,
}

/// Configuration for a single Parametric EQ band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBandConfig {
    /// Whether this band is active.
    pub enabled: bool,
    /// Biquad filter shape.
    pub kind: BiquadKind,
    /// Center or corner frequency in Hz.
    pub freq_hz: f32,
    /// Band gain in dB (used by peaking and shelf filters).
    pub gain_db: f32,
    /// Quality factor (`Q`).
    pub q: f32,
    /// Channel target (`Both`, `Left`, or `Right`).
    pub channel: EqChannelTarget,
}

impl Default for EqBandConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            kind: BiquadKind::Peaking,
            freq_hz: 1_000.0,
            gain_db: 0.0,
            q: 0.707,
            channel: EqChannelTarget::Both,
        }
    }
}

impl EqBandConfig {
    fn sanitized(self, sample_rate_hz: f32) -> Self {
        let nyquist_cap = (sample_rate_hz * 0.49).max(20.0);
        Self {
            enabled: self.enabled,
            kind: self.kind,
            freq_hz: sanitize_param(self.freq_hz, 1_000.0, 10.0, nyquist_cap),
            gain_db: sanitize_param(self.gain_db, 0.0, -30.0, 30.0),
            q: sanitize_param(self.q, 0.707, 0.05, 30.0),
            channel: self.channel,
        }
    }
}

/// Real-time safe N-band Parametric EQ (up to [`MAX_EQ_BANDS`] pre-allocated biquads)
/// with smoothed preamp trim and frequency-response evaluation for UI curves.
#[derive(Debug, Clone)]
pub struct ParametricEqEffect {
    preamp_db: f32,
    preamp_smoother: OnePoleSmoother,
    sample_rate_hz: f32,
    band_count: usize,
    configs: [EqBandConfig; MAX_EQ_BANDS],
    filters: [BiquadFilter; MAX_EQ_BANDS],
}

impl Default for ParametricEqEffect {
    fn default() -> Self {
        Self::new(PARAM_PREAMP_DB.default, &[])
    }
}

impl ParametricEqEffect {
    /// Creates a [`ParametricEqEffect`] with `preamp_db` and initial `bands` (up to [`MAX_EQ_BANDS`]).
    pub fn new(preamp_db: f32, bands: &[EqBandConfig]) -> Self {
        let clamped_preamp = PARAM_PREAMP_DB.sanitize(preamp_db);
        let mut eq = Self {
            preamp_db: clamped_preamp,
            preamp_smoother: OnePoleSmoother::new(db_to_linear(clamped_preamp), 5.0),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_F32,
            band_count: 0,
            configs: [EqBandConfig::default(); MAX_EQ_BANDS],
            filters: [BiquadFilter::default(); MAX_EQ_BANDS],
        };
        eq.preamp_smoother.prepare(DEFAULT_SAMPLE_RATE_F32);
        eq.set_bands(bands);
        eq
    }

    /// Replaces the active band list (truncated to [`MAX_EQ_BANDS`]) without allocating.
    pub fn set_bands(&mut self, bands: &[EqBandConfig]) {
        let count = bands.len().min(MAX_EQ_BANDS);
        self.band_count = count;
        for (idx, (dst_cfg, dst_filter)) in self
            .configs
            .iter_mut()
            .zip(self.filters.iter_mut())
            .enumerate()
        {
            if let Some(&src) = bands.get(idx) {
                let clean = src.sanitized(self.sample_rate_hz);
                *dst_cfg = clean;
                if clean.enabled {
                    let coeffs = BiquadCoeffs::design(
                        clean.kind,
                        self.sample_rate_hz,
                        clean.freq_hz,
                        clean.q,
                        clean.gain_db,
                    );
                    dst_filter.set_coeffs(coeffs);
                } else {
                    dst_filter.set_coeffs(BiquadCoeffs::IDENTITY);
                    dst_filter.reset();
                }
            } else {
                *dst_cfg = EqBandConfig::default();
                dst_filter.set_coeffs(BiquadCoeffs::IDENTITY);
                dst_filter.reset();
            }
        }
    }

    /// Returns the configured band slice.
    pub fn bands(&self) -> &[EqBandConfig] {
        self.configs.get(..self.band_count).unwrap_or(&[])
    }

    /// Updates global preamp gain in dB (smoothed per-sample).
    pub fn set_preamp_db(&mut self, preamp_db: f32) {
        if preamp_db.is_finite() {
            let clamped = PARAM_PREAMP_DB.clamp(preamp_db);
            self.preamp_db = clamped;
            self.preamp_smoother.set_target(db_to_linear(clamped));
        }
    }

    /// Evaluates the combined magnitude response (preamp + all enabled bands) in dB at `freq_hz`.
    pub fn magnitude_db(&self, freq_hz: f32) -> f32 {
        let mut total_db = self.preamp_db;
        let active_configs = self.configs.get(..self.band_count).unwrap_or(&[]);
        let active_filters = self.filters.get(..self.band_count).unwrap_or(&[]);
        for (cfg, filter) in active_configs.iter().zip(active_filters.iter()) {
            if cfg.enabled {
                total_db += filter.coeffs().magnitude_db(freq_hz, self.sample_rate_hz);
            }
        }
        total_db
    }

    fn redesign_band(&mut self, idx: usize) {
        let Some(cfg) = self.configs.get_mut(idx) else {
            return;
        };
        let Some(filter) = self.filters.get_mut(idx) else {
            return;
        };
        *cfg = cfg.sanitized(self.sample_rate_hz);
        if cfg.enabled {
            filter.set_coeffs(BiquadCoeffs::design(
                cfg.kind,
                self.sample_rate_hz,
                cfg.freq_hz,
                cfg.q,
                cfg.gain_db,
            ));
        } else {
            filter.set_coeffs(BiquadCoeffs::IDENTITY);
            filter.reset();
        }
    }

    fn redesign_all(&mut self) {
        for idx in 0..self.band_count {
            self.redesign_band(idx);
        }
    }
}

impl AudioEffect for ParametricEqEffect {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, _max_block_size: usize) {
        self.sample_rate_hz = sanitize_sample_rate(sample_rate_hz);
        self.preamp_smoother.prepare(self.sample_rate_hz);
        self.redesign_all();
    }

    fn reset(&mut self) {
        self.preamp_smoother.reset();
        for filter in &mut self.filters {
            filter.reset();
        }
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if buffer.is_empty() {
            return;
        }
        // Pass 1: sanitize inputs and apply smoothed preamp trim across all channels.
        let frames = buffer.frames();
        let chans = buffer.channels_mut();
        for frame_idx in 0..frames {
            let preamp = self.preamp_smoother.next_sample();
            for ch in &mut *chans {
                if let Some(sample) = ch.get_mut(frame_idx) {
                    *sample = sanitize_sample(*sample) * preamp;
                }
            }
        }

        // Pass 2: outer-band / inner-frame keeps each biquad's state in registers.
        let active_configs = self.configs.get(..self.band_count).unwrap_or(&[]);
        let active_filters = self.filters.get_mut(..self.band_count).unwrap_or(&mut []);
        for (cfg, filter) in active_configs.iter().zip(active_filters.iter_mut()) {
            if !cfg.enabled {
                continue;
            }
            match cfg.channel {
                EqChannelTarget::Both => {
                    for (ch_idx, ch) in chans
                        .iter_mut()
                        .take(klang_dsp::MAX_AUDIO_CHANNELS)
                        .enumerate()
                    {
                        for sample in ch.iter_mut().take(frames) {
                            filter.process_channel(ch_idx, sample);
                        }
                    }
                }
                EqChannelTarget::Left => {
                    if let Some(left_ch) = chans.first_mut() {
                        for sample in left_ch.iter_mut().take(frames) {
                            filter.process_left(sample);
                        }
                    }
                }
                EqChannelTarget::Right => {
                    if let Some(right_ch) = chans.get_mut(1) {
                        for sample in right_ch.iter_mut().take(frames) {
                            filter.process_right(sample);
                        }
                    }
                }
            }
        }
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        if id == "preamp_db" {
            self.set_preamp_db(value);
            return true;
        }
        let Some(rest) = id.strip_prefix("band.") else {
            return false;
        };
        let Some((idx_str, field)) = rest.split_once('.') else {
            return false;
        };
        let Ok(idx) = idx_str.parse::<usize>() else {
            return false;
        };
        if idx >= self.band_count {
            return false;
        }
        let Some(cfg) = self.configs.get_mut(idx) else {
            return false;
        };
        match field {
            "freq_hz" => cfg.freq_hz = value,
            "gain_db" => cfg.gain_db = value,
            "q" => cfg.q = value,
            "enabled" => cfg.enabled = value >= 0.5,
            _ => return false,
        }
        self.redesign_band(idx);
        true
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        if id == "preamp_db" {
            return Some(self.preamp_db);
        }
        let rest = id.strip_prefix("band.")?;
        let (idx_str, field) = rest.split_once('.')?;
        let idx = idx_str.parse::<usize>().ok()?;
        if idx >= self.band_count {
            return None;
        }
        let cfg = self.configs.get(idx)?;
        match field {
            "freq_hz" => Some(cfg.freq_hz),
            "gain_db" => Some(cfg.gain_db),
            "q" => Some(cfg.q),
            "enabled" => Some(if cfg.enabled { 1.0 } else { 0.0 }),
            _ => None,
        }
    }
}
