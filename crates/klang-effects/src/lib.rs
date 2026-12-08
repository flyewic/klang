//! Built-in real-time safe audio effects implementing [`klang_dsp::AudioEffect`].
//!
//! Each effect lives in its own module behind a Cargo feature flag and registers itself
//! in [`EffectRegistry::with_builtins`].

#[cfg(feature = "gain")]
pub mod gain;
mod registry;

#[cfg(feature = "gain")]
pub use gain::GainEffect;
pub use registry::{EffectConstructor, EffectRegistry};

#[cfg(test)]
mod tests {
    use klang_dsp::{AudioBuffer, AudioEffect, BypassState, DspChain};

    use super::*;

    /// Contract test verifying that any [`AudioEffect`] obeys Klang's RT & descriptor invariants.
    fn assert_effect_contract(mut effect: Box<dyn AudioEffect>) {
        let desc = effect.descriptor();
        assert_ne!(desc.id, "");
        assert_ne!(desc.name, "");
        for param in desc.parameters {
            assert!(param.min <= param.default && param.default <= param.max);
        }

        effect.prepare(48_000.0, 256);

        // Empty block must be a safe no-op.
        let mut empty_l = [];
        let mut empty_r = [];
        let mut empty = AudioBuffer::new(&mut empty_l, &mut empty_r);
        effect.process(&mut empty);

        // Silence in -> finite output.
        let mut left = [0.0_f32; 256];
        let mut right = [0.0_f32; 256];
        let mut buf = AudioBuffer::new(&mut left, &mut right);
        effect.process(&mut buf);
        assert!(buf.left().iter().all(|s| s.is_finite()));
        assert!(buf.right().iter().all(|s| s.is_finite()));

        // Signal in -> finite output + valid gain reduction reading.
        let mut sig_l = [0.25_f32; 256];
        let mut sig_r = [-0.25_f32; 256];
        let mut sig_buf = AudioBuffer::new(&mut sig_l, &mut sig_r);
        effect.process(&mut sig_buf);
        assert!(sig_buf.left().iter().all(|s| s.is_finite()));
        assert!(sig_buf.right().iter().all(|s| s.is_finite()));
        assert!(effect.gain_reduction_db() <= 0.0);

        effect.reset();
    }

    #[test]
    fn all_builtin_effects_satisfy_contract() {
        let registry = EffectRegistry::with_builtins();
        assert_ne!(registry.descriptors().len(), 0);
        for desc in registry.descriptors() {
            let effect = registry.create(desc.id).expect("registered effect creates");
            assert_effect_contract(effect);
        }
    }

    #[test]
    fn dsp_chain_applies_and_bypasses_gain_effect() {
        let mut chain = DspChain::new(48_000.0, 64);
        chain.push("trim", Box::new(GainEffect::new(-6.0206)));

        let mut left = [1.0_f32; 64];
        let mut right = [1.0_f32; 64];
        let mut buf = AudioBuffer::new(&mut left, &mut right);
        chain.process(&mut buf);
        assert!((buf.left()[63] - 0.5).abs() < 0.01);

        assert!(chain.set_slot_bypass("trim", BypassState::Bypassed));
        let mut bypassed_l = [1.0_f32; 16];
        let mut bypassed_r = [1.0_f32; 16];
        let mut bypassed_buf = AudioBuffer::new(&mut bypassed_l, &mut bypassed_r);
        chain.process(&mut bypassed_buf);
        assert_eq!(bypassed_buf.left(), &[1.0_f32; 16]);
    }
}
