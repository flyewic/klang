//! Cheap, allocation-free transcendental approximations for real-time dynamics loops.
//!
//! Uses range-reduced polynomial approximations for `log2` and `exp2` (relative error well under
//! `1e-4` over the audio envelope domain), avoiding libm `log10`/`powf` calls per sample.

/// Decibels per factor of two (`20 * log10(2)`).
pub(crate) const LOG2_TO_DB: f32 = 6.020_6;
/// Reciprocal of [`LOG2_TO_DB`] (`log2(10) / 20`).
pub(crate) const INV_LOG2_TO_DB: f32 = 0.166_096_4;

/// Fast base-2 logarithm approximation for positive `x`.
///
/// Non-positive or non-finite inputs map to a small floor (`-126.0`) so callers never latch on
/// `NaN`/`Inf`.
#[inline]
pub(crate) fn fast_log2(x: f32) -> f32 {
    if x.is_infinite() && x.is_sign_positive() {
        return 127.0;
    }
    if !x.is_finite() || x <= 0.0 {
        return -126.0;
    }
    let bits = x.to_bits();
    let exponent_bits = (bits >> 23) & 0xFF;
    let exponent = i32::try_from(exponent_bits).unwrap_or(0) - 127;
    let mantissa = f32::from_bits((bits & 0x007F_FFFF) | 0x3F80_0000);
    // ln(m) = 2 * (z + z^3/3 + z^5/5 + z^7/7 + z^9/9), z = (m - 1) / (m + 1) in [0, 1/3).
    let z = (mantissa - 1.0) / (mantissa + 1.0);
    let z2 = z * z;
    let ln_m = z * (2.0 + z2 * (0.666_666_7 + z2 * (0.4 + z2 * (0.285_714_3 + z2 * 0.222_222_2))));
    f32::from(i16::try_from(exponent).unwrap_or(0)) + ln_m * std::f32::consts::LOG2_E
}

/// Fast base-2 exponential approximation.
///
/// Non-finite inputs are clamped to the representable range without producing `NaN`.
#[inline]
pub(crate) fn fast_exp2(y: f32) -> f32 {
    if y.is_nan() || (y.is_infinite() && y.is_sign_negative()) {
        return 0.0;
    }
    let y = y.clamp(-125.0, 125.0);
    let n = y.floor();
    let f = y - n;
    let x = f * std::f32::consts::LN_2;
    let exp_f = 1.0
        + x * (1.0
            + x * (0.5
                + x * (1.0 / 6.0 + x * (1.0 / 24.0 + x * (1.0 / 120.0 + x * (1.0 / 720.0))))));
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "y is clamped to [-125, 125] so floor(y) is an exact integer"
    )]
    let n_i = n as i32;
    let scale_bits = u32::try_from(n_i + 127).unwrap_or(1) << 23;
    exp_f * f32::from_bits(scale_bits)
}

/// Converts a linear amplitude to dB using [`fast_log2`].
#[cfg(any(feature = "de-esser", feature = "noise-gate"))]
#[inline]
pub(crate) fn fast_linear_to_db(linear: f32) -> f32 {
    fast_log2(linear) * LOG2_TO_DB
}

/// Converts dB to a linear amplitude using [`fast_exp2`].
#[inline]
pub(crate) fn fast_db_to_linear(db: f32) -> f32 {
    fast_exp2(db * INV_LOG2_TO_DB)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approximations_track_libm_within_tolerance() {
        for value in [1e-8_f32, 0.001, 0.05, 0.5, 1.0, 2.0, 10.0, 1_000.0] {
            let expected = value.log2();
            let actual = fast_log2(value);
            assert!(
                (actual - expected).abs() < 2e-4,
                "log2({value}): expected {expected}, got {actual}"
            );
            #[cfg(any(feature = "de-esser", feature = "noise-gate"))]
            assert!((fast_linear_to_db(value) - 20.0 * value.log10()).abs() < 2e-3);
        }
        for db in [-80.0_f32, -24.0, -6.0, 0.0, 6.0, 24.0] {
            let expected = 10.0_f32.powf(db / 20.0);
            let actual = fast_db_to_linear(db);
            assert!(
                ((actual - expected) / expected).abs() < 2e-4,
                "db_to_linear({db}): expected {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn approximations_are_finite_for_extreme_and_non_finite_inputs() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -1.0] {
            assert!(fast_log2(value).is_finite());
            assert!(fast_exp2(value).is_finite());
        }
        assert!(fast_log2(f32::INFINITY) > 0.0);
        assert!(fast_exp2(1_000.0).is_finite());
        assert!(fast_exp2(f32::NEG_INFINITY).abs() < 1e-6);
    }
}
