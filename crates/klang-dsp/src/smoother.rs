//! Real-time safe one-pole exponential parameter smoother and envelope follower.

/// Computes a one-pole exponential decay coefficient `exp(-1 / (tau * sr))` for `time_ms`
/// at `sample_rate_hz` (clamping `tau` to `>= 0.1 ms` and sanitizing the sample rate).
pub fn exp_decay_coeff(time_ms: f32, sample_rate_hz: f32) -> f32 {
    let sr = crate::sanitize_sample_rate(sample_rate_hz);
    let tau_secs = if time_ms.is_finite() {
        (time_ms * 0.001).max(1e-4)
    } else {
        1e-4
    };
    (-1.0 / (tau_secs * sr)).exp()
}

/// Real-time safe asymmetric attack/release peak envelope follower with denormal flushing.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvelopeFollower {
    attack_coeff: f32,
    release_coeff: f32,
    value: f32,
}

impl EnvelopeFollower {
    /// Creates an envelope follower configured for `attack_ms` and `release_ms` at `sample_rate_hz`.
    pub fn new(attack_ms: f32, release_ms: f32, sample_rate_hz: f32) -> Self {
        let mut env = Self::default();
        env.set_times(attack_ms, release_ms, sample_rate_hz);
        env
    }

    /// Recomputes attack and release coefficients for `attack_ms`, `release_ms`, and `sample_rate_hz`.
    pub fn set_times(&mut self, attack_ms: f32, release_ms: f32, sample_rate_hz: f32) {
        self.attack_coeff = exp_decay_coeff(attack_ms, sample_rate_hz);
        self.release_coeff = exp_decay_coeff(release_ms, sample_rate_hz);
    }

    /// Resets the envelope level to `0.0`.
    pub const fn reset(&mut self) {
        self.value = 0.0;
    }

    /// Returns the current envelope level.
    pub const fn value(&self) -> f32 {
        self.value
    }

    /// Advances the envelope by one sample toward `input`.
    #[inline]
    pub fn process_sample(&mut self, input: f32) -> f32 {
        let coeff = if input > self.value {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        self.value = coeff * self.value + (1.0 - coeff) * input;
        self.value
    }

    /// Flushes sub-denormal envelope values (`< 1e-12`) to `0.0` (call once per block).
    #[inline]
    pub const fn flush_denormals(&mut self) {
        if self.value < 1e-12 {
            self.value = 0.0;
        }
    }
}

/// One-pole low-pass parameter smoother preventing zipper noise on RT audio threads.
#[derive(Debug, Clone, Copy)]
pub struct OnePoleSmoother {
    current: f32,
    target: f32,
    coeff: f32,
    time_ms: f32,
}

impl OnePoleSmoother {
    /// Creates a new smoother initialized to `initial` with smoothing time `time_ms`.
    pub fn new(initial: f32, time_ms: f32) -> Self {
        let initial = crate::sanitize_sample(initial);
        let time_ms = crate::sanitize_param(time_ms, 5.0, 0.1, f32::MAX);
        Self {
            current: initial,
            target: initial,
            coeff: 0.01,
            time_ms,
        }
    }

    /// Recomputes the smoothing coefficient for `sample_rate_hz` (call in `prepare`).
    pub fn prepare(&mut self, sample_rate_hz: f32) {
        self.coeff = 1.0 - exp_decay_coeff(self.time_ms, sample_rate_hz);
    }

    /// Updates the target value (non-finite values are ignored).
    pub fn set_target(&mut self, target: f32) {
        if target.is_finite() {
            self.target = target;
        }
    }

    /// Snaps the current value immediately to the target (call in `reset`).
    pub const fn reset(&mut self) {
        self.current = self.target;
    }

    /// Snaps both current and target to `value` (non-finite values are ignored).
    pub fn reset_to(&mut self, value: f32) {
        if value.is_finite() {
            self.current = value;
            self.target = value;
        }
    }

    /// Returns the current target value.
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Advances the smoother by one sample and returns the smoothed value.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let diff = self.target - self.current;
        if diff.abs() < 1e-15 {
            self.current = self.target;
        } else {
            self.current += diff * self.coeff;
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoother_converges_without_overshoot() {
        let mut s = OnePoleSmoother::new(0.0, 5.0);
        s.prepare(48_000.0);
        s.set_target(1.0);

        let mut prev = 0.0;
        for _ in 0..2_000 {
            let v = s.next_sample();
            assert!(v.is_finite());
            assert!(v >= prev && v <= 1.0 + 1e-6);
            prev = v;
        }
        assert!((prev - 1.0).abs() < 1e-3);
    }

    #[test]
    fn envelope_follower_tracks_attack_release_and_flushes_denormals() {
        let mut env = EnvelopeFollower::new(1.0, 20.0, 48_000.0);
        for _ in 0..480 {
            env.process_sample(1.0);
        }
        assert!(env.value() > 0.99);

        for _ in 0..4_800 {
            env.process_sample(0.0);
        }
        assert!(env.value() < 0.01);

        for _ in 0..40_000 {
            env.process_sample(0.0);
        }
        env.flush_denormals();
        assert_eq!(env.value(), 0.0);
    }
}
