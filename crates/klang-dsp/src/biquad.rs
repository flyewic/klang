//! Real-time safe stereo RBJ biquad filter (Direct Form II Transposed).

use std::f32::consts::PI;

/// Biquad filter shape matching Audio EQ Cookbook / EqualizerAPO filter types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BiquadKind {
    /// Peaking EQ (`PK`).
    Peaking,
    /// Low-shelf (`LSC`).
    LowShelf,
    /// High-shelf (`HSC`).
    HighShelf,
    /// Second-order low-pass (`LP`).
    LowPass,
    /// Second-order high-pass (`HP`).
    HighPass,
    /// Constant 0 dB peak gain band-pass (`BP`).
    BandPass,
    /// Notch / band-reject (`NO`).
    Notch,
}

/// Normalized biquad filter coefficients (`a0 == 1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    /// Feedforward coefficient `b0 / a0`.
    pub b0: f32,
    /// Feedforward coefficient `b1 / a0`.
    pub b1: f32,
    /// Feedforward coefficient `b2 / a0`.
    pub b2: f32,
    /// Feedback coefficient `a1 / a0`.
    pub a1: f32,
    /// Feedback coefficient `a2 / a0`.
    pub a2: f32,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl BiquadCoeffs {
    /// Unity pass-through coefficients.
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Computes normalized RBJ Audio EQ Cookbook coefficients.
    ///
    /// Clamps frequency safely below Nyquist and `q` to a positive minimum to guarantee
    /// finite, stable filter coefficients.
    pub fn design(
        kind: BiquadKind,
        sample_rate_hz: f32,
        freq_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Self {
        if !sample_rate_hz.is_finite()
            || !freq_hz.is_finite()
            || !q.is_finite()
            || !gain_db.is_finite()
        {
            return Self::IDENTITY;
        }
        let sr = crate::sanitize_sample_rate(sample_rate_hz);
        let nyquist = sr * 0.49;
        let f0 = freq_hz.clamp(10.0, nyquist);
        let q = q.clamp(0.05, 30.0);
        let gain_db = gain_db.clamp(-36.0, 36.0);

        let w0 = 2.0 * PI * f0 / sr;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * q);
        let amp = 10.0_f32.powf(gain_db / 40.0);

        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadKind::Peaking => (
                1.0 + alpha * amp,
                -2.0 * cos_w0,
                1.0 - alpha * amp,
                1.0 + alpha / amp,
                -2.0 * cos_w0,
                1.0 - alpha / amp,
            ),
            BiquadKind::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * amp.sqrt() * alpha;
                let ap1 = amp + 1.0;
                let am1 = amp - 1.0;
                (
                    amp * (ap1 - am1 * cos_w0 + two_sqrt_a_alpha),
                    2.0 * amp * (am1 - ap1 * cos_w0),
                    amp * (ap1 - am1 * cos_w0 - two_sqrt_a_alpha),
                    ap1 + am1 * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * (am1 + ap1 * cos_w0),
                    ap1 + am1 * cos_w0 - two_sqrt_a_alpha,
                )
            }
            BiquadKind::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * amp.sqrt() * alpha;
                let ap1 = amp + 1.0;
                let am1 = amp - 1.0;
                (
                    amp * (ap1 + am1 * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * amp * (am1 + ap1 * cos_w0),
                    amp * (ap1 + am1 * cos_w0 - two_sqrt_a_alpha),
                    ap1 - am1 * cos_w0 + two_sqrt_a_alpha,
                    2.0 * (am1 - ap1 * cos_w0),
                    ap1 - am1 * cos_w0 - two_sqrt_a_alpha,
                )
            }
            BiquadKind::LowPass => (
                (1.0 - cos_w0) * 0.5,
                1.0 - cos_w0,
                (1.0 - cos_w0) * 0.5,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            BiquadKind::HighPass => (
                f32::midpoint(1.0, cos_w0),
                -(1.0 + cos_w0),
                f32::midpoint(1.0, cos_w0),
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            BiquadKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha),
            BiquadKind::Notch => (
                1.0,
                -2.0 * cos_w0,
                1.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
        };

        if a0.abs() < 1e-12 || !a0.is_finite() {
            return Self::IDENTITY;
        }
        let inv_a0 = 1.0 / a0;
        let out = Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        };
        if out.b0.is_finite()
            && out.b1.is_finite()
            && out.b2.is_finite()
            && out.a1.is_finite()
            && out.a2.is_finite()
        {
            out
        } else {
            Self::IDENTITY
        }
    }

    /// Evaluates the filter's magnitude response in dB at `freq_hz`.
    pub fn magnitude_db(&self, freq_hz: f32, sample_rate_hz: f32) -> f32 {
        let sr = crate::sanitize_sample_rate(sample_rate_hz);
        let w = 2.0 * PI * freq_hz.clamp(1.0, sr * 0.499) / sr;
        let (sin_w, cos_w) = w.sin_cos();
        let cos_double = 2.0 * cos_w * cos_w - 1.0;
        let sin_double = 2.0 * sin_w * cos_w;

        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_double;
        let num_im = -(self.b1 * sin_w + self.b2 * sin_double);
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_double;
        let den_im = -(self.a1 * sin_w + self.a2 * sin_double);

        let num_sq = num_re * num_re + num_im * num_im;
        let den_sq = (den_re * den_re + den_im * den_im).max(1e-24);
        crate::linear_to_db((num_sq / den_sq).sqrt())
    }
}

/// Stereo Direct Form II Transposed biquad filter (zero allocations).
#[derive(Debug, Clone, Copy, Default)]
pub struct BiquadFilter {
    coeffs: BiquadCoeffs,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl BiquadFilter {
    /// Creates a new filter initialized with `coeffs`.
    pub const fn new(coeffs: BiquadCoeffs) -> Self {
        Self {
            coeffs,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    /// Replaces the filter coefficients without clearing delay state.
    pub const fn set_coeffs(&mut self, coeffs: BiquadCoeffs) {
        self.coeffs = coeffs;
    }

    /// Returns the active coefficients.
    pub const fn coeffs(&self) -> BiquadCoeffs {
        self.coeffs
    }

    /// Clears internal filter delay state.
    pub const fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    /// Processes a single stereo sample pair in place.
    #[inline]
    pub fn process_stereo(&mut self, left: &mut f32, right: &mut f32) {
        let c = self.coeffs;

        let x_l = crate::sanitize_sample(*left);
        let y_l = c.b0 * x_l + self.z1_l;
        self.z1_l = flush_denormal(c.b1 * x_l - c.a1 * y_l + self.z2_l);
        self.z2_l = flush_denormal(c.b2 * x_l - c.a2 * y_l);
        *left = y_l;

        let x_r = crate::sanitize_sample(*right);
        let y_r = c.b0 * x_r + self.z1_r;
        self.z1_r = flush_denormal(c.b1 * x_r - c.a1 * y_r + self.z2_r);
        self.z2_r = flush_denormal(c.b2 * x_r - c.a2 * y_r);
        *right = y_r;
    }

    /// Processes only the left channel in place.
    #[inline]
    pub fn process_left(&mut self, left: &mut f32) {
        let c = self.coeffs;
        let x_l = crate::sanitize_sample(*left);
        let y_l = c.b0 * x_l + self.z1_l;
        self.z1_l = flush_denormal(c.b1 * x_l - c.a1 * y_l + self.z2_l);
        self.z2_l = flush_denormal(c.b2 * x_l - c.a2 * y_l);
        *left = y_l;
    }

    /// Processes only the right channel in place.
    #[inline]
    pub fn process_right(&mut self, right: &mut f32) {
        let c = self.coeffs;
        let x_r = crate::sanitize_sample(*right);
        let y_r = c.b0 * x_r + self.z1_r;
        self.z1_r = flush_denormal(c.b1 * x_r - c.a1 * y_r + self.z2_r);
        self.z2_r = flush_denormal(c.b2 * x_r - c.a2 * y_r);
        *right = y_r;
    }

    /// Processes a mono sample using the left-channel state (useful for sidechain detectors).
    #[inline]
    pub fn process_mono(&mut self, x: f32) -> f32 {
        let x = crate::sanitize_sample(x);
        let c = self.coeffs;
        let y = c.b0 * x + self.z1_l;
        self.z1_l = flush_denormal(c.b1 * x - c.a1 * y + self.z2_l);
        self.z2_l = flush_denormal(c.b2 * x - c.a2 * y);
        y
    }
}

#[inline]
fn flush_denormal(v: f32) -> f32 {
    if v.abs() < 1e-20 { 0.0 } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaking_filter_boosts_center_frequency_and_passes_dc() {
        let coeffs = BiquadCoeffs::design(BiquadKind::Peaking, 48_000.0, 1_000.0, 1.0, 6.0);
        let center_db = coeffs.magnitude_db(1_000.0, 48_000.0);
        let low_db = coeffs.magnitude_db(20.0, 48_000.0);
        assert!((center_db - 6.0).abs() < 0.05, "center_db={center_db}");
        assert!(low_db.abs() < 0.1, "low_db={low_db}");
    }

    #[test]
    fn highpass_attenuates_low_frequencies() {
        let coeffs = BiquadCoeffs::design(BiquadKind::HighPass, 48_000.0, 500.0, 0.707, 0.0);
        assert!(coeffs.magnitude_db(50.0, 48_000.0) < -30.0);
        assert!(coeffs.magnitude_db(5_000.0, 48_000.0).abs() < 0.2);
    }

    #[test]
    fn identity_filter_passes_signal_unchanged() {
        let mut f = BiquadFilter::new(BiquadCoeffs::IDENTITY);
        let (mut l, mut r) = (0.42, -0.73);
        f.process_stereo(&mut l, &mut r);
        assert!((l - 0.42).abs() < 1e-6);
        assert!((r + 0.73).abs() < 1e-6);
    }
}
