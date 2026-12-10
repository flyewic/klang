//! Real-time safe stereo Peak/RMS metering and lock-free torn-free atomic snapshot bridge.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::buffer::AudioBuffer;
use crate::{DEFAULT_SAMPLE_RATE_F32, db_to_linear, linear_to_db};

/// Minimum displayed meter level in dBFS.
pub const METER_FLOOR_DB: f32 = -120.0;

/// Raw linear stereo meter values produced on the RT thread (zero `log10`/`sqrt` on RT).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LinearMeterReading {
    /// Left channel linear peak amplitude (`>= 0.0`).
    pub peak_l: f32,
    /// Right channel linear peak amplitude (`>= 0.0`).
    pub peak_r: f32,
    /// Left channel mean-squared amplitude (`>= 0.0`).
    pub rms_l_sq: f32,
    /// Right channel mean-squared amplitude (`>= 0.0`).
    pub rms_r_sq: f32,
    /// Dynamics gain reduction in dB (`<= 0.0`).
    pub gr_db: f32,
}

impl LinearMeterReading {
    /// Converts raw linear amplitudes to dBFS (intended to be called off-RT).
    pub fn to_db(self) -> MeterReading {
        MeterReading {
            peak_l_db: linear_to_db(self.peak_l),
            peak_r_db: linear_to_db(self.peak_r),
            rms_l_db: linear_to_db(self.rms_l_sq.max(0.0).sqrt()),
            rms_r_db: linear_to_db(self.rms_r_sq.max(0.0).sqrt()),
            gr_db: self.gr_db,
        }
    }
}

/// Stereo Peak, RMS, and dynamics gain-reduction reading in dB.
#[derive(Debug, Clone, Copy, PartialEq)]
#[expect(
    clippy::struct_field_names,
    reason = "explicit _db unit suffixes prevent linear/dB confusion and match telemetry wire fields"
)]
pub struct MeterReading {
    /// Left channel peak level in dBFS.
    pub peak_l_db: f32,
    /// Right channel peak level in dBFS.
    pub peak_r_db: f32,
    /// Left channel RMS level in dBFS.
    pub rms_l_db: f32,
    /// Right channel RMS level in dBFS.
    pub rms_r_db: f32,
    /// Dynamics gain reduction in dB (`<= 0.0`).
    pub gr_db: f32,
}

impl Default for MeterReading {
    fn default() -> Self {
        Self::SILENCE
    }
}

impl MeterReading {
    /// Silent meter reading (`-120.0 dBFS`, `0.0 dB` gain reduction).
    pub const SILENCE: Self = Self {
        peak_l_db: METER_FLOOR_DB,
        peak_r_db: METER_FLOOR_DB,
        rms_l_db: METER_FLOOR_DB,
        rms_r_db: METER_FLOOR_DB,
        gr_db: 0.0,
    };
}

/// Real-time safe stereo Peak/RMS meter with smooth ballistic release.
#[derive(Debug, Clone, Copy)]
pub struct StereoMeter {
    peak_l: f32,
    peak_r: f32,
    rms_l_sq: f32,
    rms_r_sq: f32,
    gr_db: f32,
    release_coeff: f32,
    rms_coeff: f32,
}

impl Default for StereoMeter {
    fn default() -> Self {
        let mut meter = Self {
            peak_l: 0.0,
            peak_r: 0.0,
            rms_l_sq: 0.0,
            rms_r_sq: 0.0,
            gr_db: 0.0,
            release_coeff: 0.999,
            rms_coeff: 0.001,
        };
        meter.prepare(DEFAULT_SAMPLE_RATE_F32);
        meter
    }
}

impl StereoMeter {
    /// Updates ballistic time constants for `sample_rate_hz` (call off-RT in `prepare`).
    pub fn prepare(&mut self, sample_rate_hz: f32) {
        // ~300 ms peak release, ~100 ms RMS integration window.
        self.release_coeff = crate::exp_decay_coeff(300.0, sample_rate_hz);
        self.rms_coeff = 1.0 - crate::exp_decay_coeff(100.0, sample_rate_hz);
    }

    /// Resets meter levels to silence.
    pub const fn reset(&mut self) {
        self.peak_l = 0.0;
        self.peak_r = 0.0;
        self.rms_l_sq = 0.0;
        self.rms_r_sq = 0.0;
        self.gr_db = 0.0;
    }

    /// Analyzes one stereo audio block and records dynamics gain reduction (RT-safe).
    pub fn analyze(&mut self, buffer: &AudioBuffer<'_>, gr_db: f32) {
        let rel = self.release_coeff;
        let rms_c = self.rms_coeff;
        let mut pk_l = self.peak_l;
        let mut pk_r = self.peak_r;
        let mut rms_l = self.rms_l_sq;
        let mut rms_r = self.rms_r_sq;

        let left = buffer.left();
        let right = buffer.right();
        if right.is_empty() {
            for &raw_l in left {
                let l = crate::sanitize_sample(raw_l);
                let abs_l = l.abs();
                pk_l = if abs_l > pk_l { abs_l } else { pk_l * rel };
                rms_l += (l * l - rms_l) * rms_c;
            }
            pk_r = pk_l;
            rms_r = rms_l;
        } else {
            for (&raw_l, &raw_r) in left.iter().zip(right.iter()) {
                let l = crate::sanitize_sample(raw_l);
                let r = crate::sanitize_sample(raw_r);
                let abs_l = l.abs();
                let abs_r = r.abs();
                pk_l = if abs_l > pk_l { abs_l } else { pk_l * rel };
                pk_r = if abs_r > pk_r { abs_r } else { pk_r * rel };
                rms_l += (l * l - rms_l) * rms_c;
                rms_r += (r * r - rms_r) * rms_c;
            }
        }

        self.peak_l = if pk_l < 1e-12 { 0.0 } else { pk_l };
        self.peak_r = if pk_r < 1e-12 { 0.0 } else { pk_r };
        self.rms_l_sq = if rms_l < 1e-12 { 0.0 } else { rms_l };
        self.rms_r_sq = if rms_r < 1e-12 { 0.0 } else { rms_r };
        self.gr_db = if gr_db.is_finite() {
            gr_db.min(0.0)
        } else {
            0.0
        };
    }

    /// Returns the raw linear meter values without performing `log10` or `sqrt`.
    pub const fn linear_reading(&self) -> LinearMeterReading {
        LinearMeterReading {
            peak_l: self.peak_l,
            peak_r: self.peak_r,
            rms_l_sq: self.rms_l_sq,
            rms_r_sq: self.rms_r_sq,
            gr_db: self.gr_db,
        }
    }

    /// Returns the current meter levels in dBFS.
    pub fn reading(&self) -> MeterReading {
        self.linear_reading().to_db()
    }
}

/// Wait-free, torn-free seqlock atomic snapshot shared between a PipeWire RT callback and
/// the off-RT telemetry server. Stores raw linear amplitudes so `log10`/`sqrt` only run off-RT.
#[derive(Debug)]
pub struct AtomicMeterSnapshot {
    /// Even = stable; odd = writer updating.
    seq: AtomicU32,
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    rms_l_sq: AtomicU32,
    rms_r_sq: AtomicU32,
    gr_db: AtomicU32,
}

impl Default for AtomicMeterSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicMeterSnapshot {
    /// Creates a silent atomic meter snapshot.
    pub fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            peak_l: AtomicU32::new(0.0_f32.to_bits()),
            peak_r: AtomicU32::new(0.0_f32.to_bits()),
            rms_l_sq: AtomicU32::new(0.0_f32.to_bits()),
            rms_r_sq: AtomicU32::new(0.0_f32.to_bits()),
            gr_db: AtomicU32::new(0.0_f32.to_bits()),
        }
    }

    /// Stores raw linear amplitudes from the RT thread (wait-free, zero `log10`/`sqrt`).
    pub fn store_linear(&self, reading: LinearMeterReading) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        self.peak_l
            .store(reading.peak_l.to_bits(), Ordering::Relaxed);
        self.peak_r
            .store(reading.peak_r.to_bits(), Ordering::Relaxed);
        self.rms_l_sq
            .store(reading.rms_l_sq.to_bits(), Ordering::Relaxed);
        self.rms_r_sq
            .store(reading.rms_r_sq.to_bits(), Ordering::Relaxed);
        self.gr_db.store(reading.gr_db.to_bits(), Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    /// Stores a dBFS reading (convenience wrapper converting to linear).
    pub fn store(&self, reading: MeterReading) {
        let to_lin = |db: f32| {
            if db <= METER_FLOOR_DB {
                0.0
            } else {
                db_to_linear(db)
            }
        };
        let rms_l = to_lin(reading.rms_l_db);
        let rms_r = to_lin(reading.rms_r_db);
        self.store_linear(LinearMeterReading {
            peak_l: to_lin(reading.peak_l_db),
            peak_r: to_lin(reading.peak_r_db),
            rms_l_sq: rms_l * rms_l,
            rms_r_sq: rms_r * rms_r,
            gr_db: reading.gr_db,
        });
    }

    /// Loads a consistent reading off-RT and converts linear amplitudes to dBFS.
    pub fn load(&self) -> MeterReading {
        // Bounded retry loop prevents torn reads without ever blocking the RT writer.
        for _ in 0..8 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let linear = LinearMeterReading {
                peak_l: f32::from_bits(self.peak_l.load(Ordering::Relaxed)),
                peak_r: f32::from_bits(self.peak_r.load(Ordering::Relaxed)),
                rms_l_sq: f32::from_bits(self.rms_l_sq.load(Ordering::Relaxed)),
                rms_r_sq: f32::from_bits(self.rms_r_sq.load(Ordering::Relaxed)),
                gr_db: f32::from_bits(self.gr_db.load(Ordering::Relaxed)),
            };
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                return linear.to_db();
            }
        }
        MeterReading::SILENCE
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use super::*;

    #[test]
    fn stereo_meter_tracks_full_scale_sine_rms_decay_and_nan() {
        let mut meter = StereoMeter::default();
        let mut left = [0.0_f32; 256];
        let mut right = [0.0_f32; 256];

        // 1 kHz sine at 0 dBFS peak on L (~ -3.01 dB RMS) and -6 dBFS on R (~ -9.03 dB RMS).
        let mut phase = 0_usize;
        for _ in 0..60 {
            for i in 0..256 {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "small test index"
                )]
                let s = (2.0 * PI * 1_000.0 * (phase as f32) / DEFAULT_SAMPLE_RATE_F32).sin();
                left[i] = s;
                right[i] = 0.5 * s;
                phase += 1;
            }
            let buf = AudioBuffer::new(&mut left, &mut right);
            meter.analyze(&buf, -3.5);
        }

        let reading = meter.reading();
        assert!(
            (reading.peak_l_db - 0.0).abs() < 0.15,
            "peak_l={}",
            reading.peak_l_db
        );
        assert!(
            (reading.rms_l_db - (-3.01)).abs() < 0.4,
            "rms_l={}",
            reading.rms_l_db
        );
        assert!(
            (reading.peak_r_db - (-6.02)).abs() < 0.15,
            "peak_r={}",
            reading.peak_r_db
        );
        assert!((reading.gr_db - (-3.5)).abs() < 1e-6);

        let atomic = AtomicMeterSnapshot::new();
        atomic.store_linear(meter.linear_reading());
        assert_eq!(atomic.load(), reading);

        // Peak decays smoothly on silence and NaN inputs never corrupt the meter.
        let mut nan_l = [f32::NAN; 256];
        let mut nan_r = [f32::INFINITY; 256];
        for _ in 0..20 {
            let buf = AudioBuffer::new(&mut nan_l, &mut nan_r);
            meter.analyze(&buf, f32::NAN);
        }
        let decayed = meter.reading();
        assert!(decayed.peak_l_db < reading.peak_l_db - 1.0);
        assert!(decayed.peak_l_db.is_finite());
        assert_eq!(decayed.gr_db, 0.0);
    }
}
