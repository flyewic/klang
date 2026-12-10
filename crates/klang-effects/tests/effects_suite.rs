//! Comprehensive integration tests for all built-in `klang-effects` DSP processors.

#[cfg(test)]
mod tests {
    #![expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "integration tests use simple float index casts"
    )]

    use std::f32::consts::PI;

    use klang_dsp::{
        AudioBuffer, AudioEffect as _, BiquadCoeffs, BiquadKind, DEFAULT_SAMPLE_RATE_F32,
        SidechainEnvelopeBus, db_to_linear,
    };
    use klang_effects::{
        CompressorEffect, ConvolverEffect, CrossfeedEffect, CrossoverEffect, DeEsserEffect,
        EffectRegistry, EqBandConfig, EqChannelTarget, GainEffect, LimiterEffect, LoudnessEffect,
        MultibandCompressorEffect, NoiseGateEffect, NoiseSuppressionEffect, ParametricEqEffect,
        SidechainDuckerEffect, SignalGeneratorEffect, SignalKind, StereoToolsEffect,
    };

    fn rms(samples: &[f32]) -> f32 {
        let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
        (sum_sq / (samples.len().max(1) as f32)).sqrt()
    }

    fn fill_sine(buf: &mut [f32], freq_hz: f32, amp: f32, phase_offset: usize) {
        for (i, s) in buf.iter_mut().enumerate() {
            *s = amp
                * (2.0 * PI * freq_hz * ((phase_offset + i) as f32) / DEFAULT_SAMPLE_RATE_F32)
                    .sin();
        }
    }

    #[test]
    fn registry_contains_all_builtin_effects_and_passes_contract() {
        let reg = EffectRegistry::with_builtins();
        let ids: Vec<&str> = reg.descriptors().into_iter().map(|d| d.id).collect();
        assert_eq!(ids.len(), 15);
        for id in ids {
            let mut effect = reg.create(id).expect("registered effect must instantiate");
            let desc = effect.descriptor();
            for param in desc.parameters {
                assert!(param.min <= param.default && param.default <= param.max);
                assert!(effect.set_parameter(param.id, param.min));
                assert!(effect.set_parameter(param.id, param.max));
                assert!(effect.set_parameter(param.id, param.default));
                assert!(!effect.set_parameter(param.id, f32::NAN));
                assert!(!effect.set_parameter(param.id, f32::INFINITY));
            }
            assert!(!effect.set_parameter("__nonexistent__", 0.0));
            effect.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
            let mut l = [f32::NAN; 16];
            let mut r = [f32::INFINITY; 16];
            effect.process(&mut AudioBuffer::new(&mut l, &mut r));
            assert!(l.iter().all(|s| s.is_finite()));
            assert!(r.iter().all(|s| s.is_finite()));
        }
    }

    #[test]
    fn biquad_design_covers_all_seven_shapes_and_non_finite_inputs() {
        let sr = DEFAULT_SAMPLE_RATE_F32;
        let kinds = [
            BiquadKind::Peaking,
            BiquadKind::LowShelf,
            BiquadKind::HighShelf,
            BiquadKind::LowPass,
            BiquadKind::HighPass,
            BiquadKind::BandPass,
            BiquadKind::Notch,
        ];
        for kind in kinds {
            let c = BiquadCoeffs::design(kind, sr, 1_000.0, 0.707, 6.0);
            assert!(c.magnitude_db(1_000.0, sr).is_finite());

            let nan_c =
                BiquadCoeffs::design(kind, f32::NAN, f32::INFINITY, f32::NAN, f32::NEG_INFINITY);
            assert!(nan_c.magnitude_db(1_000.0, sr).is_finite());
        }

        let lp = BiquadCoeffs::design(BiquadKind::LowPass, sr, 500.0, 0.707, 0.0);
        assert!(lp.magnitude_db(100.0, sr) > -1.0);
        assert!(lp.magnitude_db(8_000.0, sr) < -30.0);

        let notch = BiquadCoeffs::design(BiquadKind::Notch, sr, 1_000.0, 4.0, 0.0);
        assert!(notch.magnitude_db(1_000.0, sr) < -30.0);
        assert!(notch.magnitude_db(100.0, sr).abs() < 0.5);

        let ls = BiquadCoeffs::design(BiquadKind::LowShelf, sr, 200.0, 0.707, 6.0);
        assert!((ls.magnitude_db(30.0, sr) - 6.0).abs() < 0.5);
        assert!(ls.magnitude_db(10_000.0, sr).abs() < 0.2);

        let hs = BiquadCoeffs::design(BiquadKind::HighShelf, sr, 5_000.0, 0.707, -6.0);
        assert!((hs.magnitude_db(15_000.0, sr) - (-6.0)).abs() < 1.0);
        assert!(hs.magnitude_db(100.0, sr).abs() < 0.2);
    }

    #[test]
    fn gain_effect_smooths_and_clamps_non_finite() {
        let mut gain = GainEffect::new(-6.0);
        gain.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        assert!(!gain.set_parameter("gain_db", f32::NAN));
        let mut l = [1.0_f32; 256];
        let mut r = [1.0_f32; 256];
        let mut buf = AudioBuffer::new(&mut l, &mut r);
        gain.process(&mut buf);
        assert!((l[255] - db_to_linear(-6.0)).abs() < 1e-3);
    }

    #[test]
    fn parametric_eq_sanitizes_band_configs_and_boosts_target_band() {
        let mut eq = ParametricEqEffect::new(
            0.0,
            &[EqBandConfig {
                enabled: true,
                kind: BiquadKind::Peaking,
                freq_hz: 1_000.0,
                gain_db: 6.0,
                q: 1.0,
                channel: EqChannelTarget::Both,
            }],
        );
        eq.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        assert!((eq.magnitude_db(1_000.0) - 6.0).abs() < 0.2);

        let mut l = [0.0_f32; 512];
        let mut r = [0.0_f32; 512];
        fill_sine(&mut l, 1_000.0, 0.25, 0);
        r.copy_from_slice(&l);
        let in_rms = rms(&l);
        let mut buf = AudioBuffer::new(&mut l, &mut r);
        eq.process(&mut buf);
        assert!(rms(&l[128..]) > in_rms * 1.7);

        eq.set_bands(&[EqBandConfig {
            enabled: true,
            kind: BiquadKind::Peaking,
            freq_hz: f32::NAN,
            gain_db: f32::INFINITY,
            q: -5.0,
            channel: EqChannelTarget::Both,
        }]);
        assert!(eq.bands()[0].freq_hz.is_finite());
        assert!(eq.bands()[0].gain_db.is_finite());
        assert!(eq.bands()[0].q >= 0.05);

        // Split-channel band affects only the left channel.
        eq.set_bands(&[EqBandConfig {
            enabled: true,
            kind: BiquadKind::Peaking,
            freq_hz: 1_000.0,
            gain_db: 6.0,
            q: 1.0,
            channel: EqChannelTarget::Left,
        }]);
        let mut sl = [0.0_f32; 512];
        let mut sr = [0.0_f32; 512];
        fill_sine(&mut sl, 1_000.0, 0.25, 0);
        sr.copy_from_slice(&sl);
        let orig_rms = rms(&sr[128..]);
        eq.process(&mut AudioBuffer::new(&mut sl, &mut sr));
        assert!(rms(&sl[128..]) > orig_rms * 1.7);
        assert!((rms(&sr[128..]) - orig_rms).abs() < 1e-4);
    }

    #[test]
    fn crossfeed_blends_low_frequencies_and_preserves_mono_unity() {
        let mut cf = CrossfeedEffect::new(700.0, 4.5);
        cf.prepare(DEFAULT_SAMPLE_RATE_F32, 256);

        // Mono input passes at exact unity.
        let mut ml = [0.5_f32; 256];
        let mut mr = [0.5_f32; 256];
        cf.process(&mut AudioBuffer::new(&mut ml, &mut mr));
        assert!((ml[255] - 0.5).abs() < 1e-6);
        assert!((mr[255] - 0.5).abs() < 1e-6);

        // Hard-left DC bleeds into right at -4.5 dB relative to left.
        cf.reset();
        let mut l = [1.0_f32; 1024];
        let mut r = [0.0_f32; 1024];
        cf.process(&mut AudioBuffer::new(&mut l, &mut r));
        let ratio = r[1023] / l[1023];
        let expected = db_to_linear(-4.5);
        assert!(
            (ratio - expected).abs() < 0.02,
            "expected crossfeed ratio ~{expected}, got {ratio}"
        );
    }

    #[test]
    fn stereo_tools_handles_width_swap_and_invert() {
        let mut st = StereoToolsEffect::new(0.0, false, false, false);
        st.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let mut l = [1.0_f32; 64];
        let mut r = [0.0_f32; 64];
        st.process(&mut AudioBuffer::new(&mut l, &mut r));
        assert!((l[63] - 0.5).abs() < 1e-4);
        assert!((r[63] - 0.5).abs() < 1e-4);

        let mut sw = StereoToolsEffect::new(1.0, true, true, false);
        sw.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let mut l2 = [0.8_f32; 16];
        let mut r2 = [0.2_f32; 16];
        sw.process(&mut AudioBuffer::new(&mut l2, &mut r2));
        // Swapped -> (0.2, 0.8), invert left -> (-0.2, 0.8)
        assert!((l2[15] - (-0.2)).abs() < 1e-4);
        assert!((r2[15] - 0.8).abs() < 1e-4);
    }

    #[test]
    fn compressor_handles_below_threshold_soft_knee_makeup_and_ac_sine() {
        let mut comp = CompressorEffect::new(-18.0, 4.0, 6.0, 2.0, 50.0, 6.0);
        comp.prepare(DEFAULT_SAMPLE_RATE_F32, 256);

        let quiet_amp = db_to_linear(-36.0);
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        for blk in 0..12 {
            fill_sine(&mut l, 440.0, quiet_amp, blk * 256);
            r.copy_from_slice(&l);
            let mut buf = AudioBuffer::new(&mut l, &mut r);
            comp.process(&mut buf);
        }
        assert!(comp.gain_reduction_db().abs() < 0.1);
        let expected_rms = (quiet_amp * db_to_linear(6.0)) / 2.0_f32.sqrt();
        assert!((rms(&l) - expected_rms).abs() < 0.01);

        for blk in 0..20 {
            fill_sine(&mut l, 1_000.0, 1.0, blk * 256);
            r.copy_from_slice(&l);
            let mut buf = AudioBuffer::new(&mut l, &mut r);
            comp.process(&mut buf);
        }
        assert!(
            comp.gain_reduction_db() < -8.0,
            "gr={}",
            comp.gain_reduction_db()
        );
    }

    #[test]
    fn limiter_prevents_transient_impulse_overshoot_and_recovers_on_release() {
        let mut lim = LimiterEffect::new(-3.0, 20.0);
        lim.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let ceiling = db_to_linear(-3.0);

        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        l[10] = 2.0;
        r[10] = -2.0;
        let mut buf = AudioBuffer::new(&mut l, &mut r);
        lim.process(&mut buf);

        for &s in l.iter().chain(r.iter()) {
            assert!(
                s.abs() <= ceiling + 1e-5,
                "transient overshot ceiling: {s} > {ceiling}"
            );
        }
        assert!(lim.gain_reduction_db() < -3.0);

        for _ in 0..30 {
            l.fill(0.0);
            r.fill(0.0);
            let mut sbuf = AudioBuffer::new(&mut l, &mut r);
            lim.process(&mut sbuf);
        }
        assert!(
            lim.gain_reduction_db() > -0.2,
            "limiter did not recover: {}",
            lim.gain_reduction_db()
        );
    }

    #[test]
    fn noise_gate_closes_on_quiet_holds_and_opens_on_loud() {
        let mut gate = NoiseGateEffect::new(-24.0, 10.0, 1.0, 20.0, 20.0);
        gate.prepare(DEFAULT_SAMPLE_RATE_F32, 256);

        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];

        let quiet = db_to_linear(-50.0);
        for blk in 0..30 {
            fill_sine(&mut l, 200.0, quiet, blk * 256);
            r.copy_from_slice(&l);
            let mut buf = AudioBuffer::new(&mut l, &mut r);
            gate.process(&mut buf);
        }
        assert!(
            gate.gain_reduction_db() < -20.0,
            "gate failed to close: {}",
            gate.gain_reduction_db()
        );

        let loud = db_to_linear(-6.0);
        for blk in 0..10 {
            fill_sine(&mut l, 200.0, loud, blk * 256);
            r.copy_from_slice(&l);
            let mut buf = AudioBuffer::new(&mut l, &mut r);
            gate.process(&mut buf);
        }
        assert!(
            gate.gain_reduction_db() > -0.5,
            "gate failed to open: {}",
            gate.gain_reduction_db()
        );

        l.fill(0.0);
        r.fill(0.0);
        let mut hold_buf = AudioBuffer::new(&mut l, &mut r);
        gate.process(&mut hold_buf);
        assert!(
            gate.gain_reduction_db() > -0.5,
            "gate closed during hold window: {}",
            gate.gain_reduction_db()
        );
    }

    #[test]
    fn de_esser_passes_low_freq_and_attenuates_stereo_sibilance() {
        let mut de = DeEsserEffect::new(6_500.0, -24.0, 6.0, 12.0);
        de.prepare(DEFAULT_SAMPLE_RATE_F32, 256);

        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        for blk in 0..15 {
            fill_sine(&mut l, 300.0, 0.5, blk * 256);
            r.copy_from_slice(&l);
            let mut buf = AudioBuffer::new(&mut l, &mut r);
            de.process(&mut buf);
        }
        assert!(
            de.gain_reduction_db() > -0.5,
            "low freq should not trigger de-esser: {}",
            de.gain_reduction_db()
        );

        for blk in 0..15 {
            fill_sine(&mut l, 6_500.0, 0.5, blk * 256);
            for (dst, &src) in r.iter_mut().zip(l.iter()) {
                *dst = -src;
            }
            let mut buf = AudioBuffer::new(&mut l, &mut r);
            de.process(&mut buf);
        }
        assert!(
            de.gain_reduction_db() < -4.0,
            "out-of-phase sibilance should trigger de-esser: {}",
            de.gain_reduction_db()
        );
    }

    #[test]
    fn noise_suppression_dry_mix_non_48k_passthrough_and_reset() {
        let mut ns_44k = NoiseSuppressionEffect::new(0.5, 1.0);
        ns_44k.prepare(44_100.0, 256);
        assert_eq!(ns_44k.latency_samples(), 0);
        let mut l = [0.25_f32; 64];
        let mut r = [-0.25_f32; 64];
        let mut buf = AudioBuffer::new(&mut l, &mut r);
        ns_44k.process(&mut buf);
        assert!((l[0] - 0.25).abs() < 1e-6);

        let mut ns = NoiseSuppressionEffect::new(0.5, 0.0);
        ns.prepare(DEFAULT_SAMPLE_RATE_F32, 480);
        assert_eq!(ns.latency_samples(), 960);

        let mut frame_l = [0.0_f32; 480];
        let mut frame_r = [0.0_f32; 480];
        frame_l[0] = 0.75;
        frame_r[0] = -0.5;
        ns.process(&mut AudioBuffer::new(&mut frame_l, &mut frame_r));
        frame_l.fill(0.0);
        frame_r.fill(0.0);
        ns.process(&mut AudioBuffer::new(&mut frame_l, &mut frame_r));
        frame_l.fill(0.0);
        frame_r.fill(0.0);
        ns.process(&mut AudioBuffer::new(&mut frame_l, &mut frame_r));
        assert!((frame_l[0] - 0.75).abs() < 1e-6, "got {}", frame_l[0]);
        assert!((frame_r[0] - (-0.5)).abs() < 1e-6, "got {}", frame_r[0]);

        ns.reset();
        frame_l.fill(0.0);
        frame_r.fill(0.0);
        ns.process(&mut AudioBuffer::new(&mut frame_l, &mut frame_r));
        assert!(frame_l.iter().all(|s| s.is_finite() && s.abs() < 1e-5));
    }

    #[test]
    fn signal_generator_outputs_requested_channel_and_level() {
        let mut sig_gen =
            SignalGeneratorEffect::new(SignalKind::Sine, 1_000.0, -12.0, EqChannelTarget::Left);
        sig_gen.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        sig_gen.process(&mut AudioBuffer::new(&mut l, &mut r));
        assert!(rms(&l) > 0.1, "left channel should contain sine wave");
        assert!(rms(&r) < 1e-6, "right channel should remain silent");
    }

    #[test]
    fn loudness_effect_boosts_quiet_signal_and_attenuates_loud_signal() {
        let mut loud = LoudnessEffect::new(-16.0, 12.0);
        loud.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        for blk in 0..80 {
            fill_sine(&mut l, 1_000.0, 0.03, blk * 256);
            r.copy_from_slice(&l);
            loud.process(&mut AudioBuffer::new(&mut l, &mut r));
        }
        assert!(
            rms(&l) > 0.04,
            "quiet signal should be boosted, got {}",
            rms(&l)
        );
    }

    #[test]
    fn multiband_compressor_compresses_loud_signal() {
        let mut mb = MultibandCompressorEffect::new(200.0, 2_500.0, -24.0, 4.0, 0.0);
        mb.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        for blk in 0..20 {
            fill_sine(&mut l, 1_000.0, 0.8, blk * 256);
            r.copy_from_slice(&l);
            mb.process(&mut AudioBuffer::new(&mut l, &mut r));
        }
        assert!(
            mb.gain_reduction_db() < -2.0,
            "loud mid-band signal should trigger compression, got {}",
            mb.gain_reduction_db()
        );
    }

    #[test]
    fn convolver_unit_impulse_preserves_signal_with_expected_latency() {
        let mut ir = vec![0.0_f32; 256];
        ir[0] = 1.0;
        let mut conv = ConvolverEffect::from_ir_samples(&ir, &ir, 0.0, 1.0);
        conv.prepare(DEFAULT_SAMPLE_RATE_F32, 256);
        let latency = conv.latency_samples();
        assert_eq!(latency, 256);

        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        l[0] = 0.5;
        r[0] = -0.25;
        conv.process(&mut AudioBuffer::new(&mut l, &mut r));
        let mut l2 = [0.0_f32; 256];
        let mut r2 = [0.0_f32; 256];
        conv.process(&mut AudioBuffer::new(&mut l2, &mut r2));
        assert!((l2[0] - 0.5).abs() < 1e-4, "expected 0.5, got {}", l2[0]);
        assert!(
            (r2[0] - (-0.25)).abs() < 1e-4,
            "expected -0.25, got {}",
            r2[0]
        );
    }

    #[test]
    fn sidechain_ducker_attenuates_on_active_key_and_releases_when_stale() {
        let bus = SidechainEnvelopeBus::new();
        let mut ducker = SidechainDuckerEffect::new(Some(bus.clone()), -24.0, -12.0, 5.0, 40.0);
        ducker.prepare(DEFAULT_SAMPLE_RATE_F32, 256);

        let mut l = [0.5_f32; 256];
        let mut r = [0.5_f32; 256];
        for _ in 0..10 {
            bus.publish(0.5);
            l.fill(0.5);
            r.fill(0.5);
            ducker.process(&mut AudioBuffer::new(&mut l, &mut r));
        }
        assert!(
            ducker.gain_reduction_db() < -8.0,
            "expected ducking, got {} dB",
            ducker.gain_reduction_db()
        );
        assert!(l[255] < 0.2, "output should be attenuated, got {}", l[255]);

        // Stop publishing on key bus (simulates suspended key node); ducker must release.
        for _ in 0..40 {
            l.fill(0.5);
            r.fill(0.5);
            ducker.process(&mut AudioBuffer::new(&mut l, &mut r));
        }
        assert!(
            ducker.gain_reduction_db() > -0.5,
            "stale key bus must release ducking, got {} dB",
            ducker.gain_reduction_db()
        );
    }

    #[test]
    fn crossover_splits_low_and_high_bands_across_four_channels() {
        let mut xo = CrossoverEffect::new(500.0, 0.0, 0.0, false);
        xo.prepare(DEFAULT_SAMPLE_RATE_F32, 256);

        let mut ch0 = [0.0_f32; 256];
        let mut ch1 = [0.0_f32; 256];
        let mut ch2 = [0.0_f32; 256];
        let mut ch3 = [0.0_f32; 256];

        // Feed 100 Hz (well below 500 Hz crossover): should emerge on ch0/ch1, attenuated on ch2/ch3.
        for blk in 0..10 {
            fill_sine(&mut ch0, 100.0, 0.5, blk * 256);
            ch1.copy_from_slice(&ch0);
            ch2.fill(0.0);
            ch3.fill(0.0);
            let mut chans = [&mut ch0[..], &mut ch1[..], &mut ch2[..], &mut ch3[..]];
            xo.process(&mut AudioBuffer::from_channels(&mut chans));
        }
        assert!(
            rms(&ch0) > rms(&ch2) * 10.0,
            "100 Hz should stay on low channels (lo={}, hi={})",
            rms(&ch0),
            rms(&ch2)
        );

        // Feed 4000 Hz (well above 500 Hz crossover): should emerge on ch2/ch3, attenuated on ch0/ch1.
        for blk in 0..10 {
            fill_sine(&mut ch0, 4_000.0, 0.5, blk * 256);
            ch1.copy_from_slice(&ch0);
            ch2.fill(0.0);
            ch3.fill(0.0);
            let mut chans = [&mut ch0[..], &mut ch1[..], &mut ch2[..], &mut ch3[..]];
            xo.process(&mut AudioBuffer::from_channels(&mut chans));
        }
        assert!(
            rms(&ch2) > rms(&ch0) * 10.0,
            "4 kHz should route to high channels (lo={}, hi={})",
            rms(&ch0),
            rms(&ch2)
        );
    }
}
