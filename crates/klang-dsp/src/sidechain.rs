//! Wait-free cross-node sidechain envelope bus for real-time audio ducking.
//!
//! Packs a block's post-chain peak amplitude (`f32`) and a monotonic 32-bit cycle counter into a
//! single `AtomicU64`. Consumers detect suspended or idle key nodes when the cycle counter stops
//! advancing and decay ducking cleanly back to 0 dB.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Wait-free shared envelope channel between a key node's [`crate::DspNodeProcessor`] and any
/// number of downstream sidechain duckers.
#[derive(Debug, Clone, Default)]
pub struct SidechainEnvelopeBus {
    packed: Arc<AtomicU64>,
}

impl SidechainEnvelopeBus {
    /// Creates a new idle sidechain envelope bus initialized to `0.0` at cycle `0`.
    pub fn new() -> Self {
        Self {
            packed: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Publishes the key node's block peak linear amplitude (`>= 0.0`) and increments the cycle
    /// stamp atomically on the RT audio thread.
    #[inline]
    pub fn publish(&self, peak_linear: f32) {
        let safe = if peak_linear.is_finite() {
            peak_linear.max(0.0)
        } else {
            0.0
        };
        let prev = self.packed.load(Ordering::Relaxed);
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "lower 32 bits store the wrapping cycle counter"
        )]
        let next_cycle = (prev as u32).wrapping_add(1);
        let packed = (u64::from(safe.to_bits()) << 32) | u64::from(next_cycle);
        self.packed.store(packed, Ordering::Relaxed);
    }

    /// Reads `(peak_linear, cycle_stamp)` atomically on the RT audio thread.
    #[inline]
    pub fn read(&self) -> (f32, u32) {
        let raw = self.packed.load(Ordering::Relaxed);
        #[expect(
            clippy::as_conversions,
            reason = "bit-packing splits u64 into two exact u32 halves"
        )]
        let bits = (raw >> 32) as u32;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "bit-packing splits u64 into two exact u32 halves"
        )]
        let cycle = raw as u32;
        let peak = f32::from_bits(bits);
        (if peak.is_finite() { peak } else { 0.0 }, cycle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_and_read_roundtrip_and_increment_cycle() {
        let bus = SidechainEnvelopeBus::new();
        assert_eq!(bus.read(), (0.0, 0));

        bus.publish(0.75);
        let (peak, c1) = bus.read();
        assert!((peak - 0.75).abs() < 1e-6);
        assert_eq!(c1, 1);

        bus.publish(f32::NAN);
        let (peak2, c2) = bus.read();
        assert_eq!(peak2, 0.0);
        assert_eq!(c2, 2);
    }
}
