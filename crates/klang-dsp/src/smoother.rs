//! Real-time safe one-pole exponential parameter smoother.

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
        let initial = if initial.is_finite() { initial } else { 0.0 };
        let time_ms = if time_ms.is_finite() {
            time_ms.max(0.1)
        } else {
            5.0
        };
        Self {
            current: initial,
            target: initial,
            coeff: 0.01,
            time_ms,
        }
    }

    /// Recomputes the smoothing coefficient for `sample_rate_hz` (call in `prepare`).
    pub fn prepare(&mut self, sample_rate_hz: f32) {
        let sr = crate::sanitize_sample_rate(sample_rate_hz);
        let tau_secs = (self.time_ms * 0.001).max(1e-4);
        self.coeff = 1.0 - (-1.0 / (tau_secs * sr)).exp();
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
}
