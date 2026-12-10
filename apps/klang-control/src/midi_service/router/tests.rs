use super::*;

#[test]
fn pickup_mode_waits_until_physical_crosses_software_gain() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.add_binding(MidiBinding {
        id: "midi-1".to_owned(),
        label: Some("Mic".to_owned()),
        enabled: true,
        device: None,
        matcher: MidiMatcher::Cc {
            channel: 0,
            controller: 3,
        },
        action: MidiAction::Gain {
            target: "mic".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Pickup,
        },
    });
    let mut gains = HashMap::new();
    gains.insert("mic".to_owned(), -12.0); // 80% of -60..0
    router.sync_software_state(gains, HashMap::new(), HashMap::new());

    // Far below software value -> ignored by pickup.
    let r1 = router.handle_message(
        "20:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 3,
            value: 20,
        },
    );
    assert_eq!(r1.dispatches, []);

    // Crosses above 80% (~102) -> picks up and dispatches.
    let r2 = router.handle_message(
        "20:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 3,
            value: 110,
        },
    );
    assert_eq!(r2.dispatches.len(), 1);
}

#[test]
fn learn_ignores_adc_jitter_and_binds_intentional_move() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router
        .start_learn(
            None,
            Some(MidiAction::Gain {
                target: "mic".to_owned(),
                min_db: -60.0,
                max_db: 6.0,
                taper: MidiTaper::AudioDb,
                takeover: MidiTakeover::Pickup,
            }),
        )
        .unwrap();

    // Jitter of 1 tick must not bind.
    let r1 = router.handle_message(
        "20:0",
        "SZ-MINICONTROL",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 50,
        },
    );
    assert!(!r1.learned);
    let r2 = router.handle_message(
        "20:0",
        "SZ-MINICONTROL",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 51,
        },
    );
    assert!(!r2.learned);

    // Move by >= 3 ticks binds and records device name.
    let r3 = router.handle_message(
        "20:0",
        "SZ-MINICONTROL",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 56,
        },
    );
    assert!(r3.learned);
    assert_eq!(router.bindings().len(), 1);
    assert_eq!(
        router.bindings()[0].device.as_deref(),
        Some("SZ-MINICONTROL")
    );
    assert_eq!(
        router.bindings()[0].matcher,
        MidiMatcher::Cc {
            channel: 0,
            controller: 7,
        }
    );
}

#[test]
fn momentary_mute_emits_enable_on_press_and_disable_on_release() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.add_binding(MidiBinding {
        id: "midi-1".to_owned(),
        label: None,
        enabled: true,
        device: None,
        matcher: MidiMatcher::Note {
            channel: 0,
            note: 36,
        },
        action: MidiAction::Mute {
            target: "mic".to_owned(),
            mode: MidiButtonMode::Momentary,
        },
    });

    let press = router.handle_message(
        "20:0",
        "Pad",
        MidiMessage::NoteOn {
            channel: 0,
            note: 36,
            velocity: 100,
        },
    );
    assert_eq!(
        press.dispatches,
        vec![MidiDispatch::SetMute {
            target: "mic".to_owned(),
            action: ToggleAction::Enable,
        }]
    );

    let release = router.handle_message(
        "20:0",
        "Pad",
        MidiMessage::NoteOff {
            channel: 0,
            note: 36,
            velocity: 0,
        },
    );
    assert_eq!(
        release.dispatches,
        vec![MidiDispatch::SetMute {
            target: "mic".to_owned(),
            action: ToggleAction::Disable,
        }]
    );
}

#[test]
fn audio_db_taper_roundtrips_with_inverse() {
    for norm in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
        let db = evaluate_gain_taper(MidiTaper::AudioDb, -60.0, 6.0, norm);
        let inv = invert_gain_taper(MidiTaper::AudioDb, -60.0, 6.0, db);
        assert!((inv - norm).abs() < 1e-4, "norm={norm}, db={db}, inv={inv}");
    }
}

#[test]
fn idle_deadband_filters_jitter_after_mark_all_idle() {
    let mut router = MidiRouter::from_config(&MidiConfig {
        idle_deadband: 3,
        ..MidiConfig::default()
    });
    router.add_binding(MidiBinding {
        id: "midi-1".to_owned(),
        label: None,
        enabled: true,
        device: None,
        matcher: MidiMatcher::Cc {
            channel: 0,
            controller: 7,
        },
        action: MidiAction::Gain {
            target: "mic".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Immediate,
        },
    });

    let first = router.handle_message(
        "20:0",
        "Pad",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 50,
        },
    );
    assert_eq!(first.dispatches.len(), 1);
    assert!(!first.suppressed_jitter);

    router.mark_all_idle();

    // 1-tick ADC jitter while idle must be suppressed.
    let jitter = router.handle_message(
        "20:0",
        "Pad",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 51,
        },
    );
    assert!(jitter.suppressed_jitter);
    assert_eq!(jitter.dispatches, []);

    // Intentional move >= deadband wakes the control back up.
    let intentional = router.handle_message(
        "20:0",
        "Pad",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 54,
        },
    );
    assert!(!intentional.suppressed_jitter);
    assert_eq!(intentional.dispatches.len(), 1);
}

#[test]
fn two_bindings_on_same_fader_both_cross_pickup_on_sweep() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    for (id, target) in [("midi-1", "mic"), ("midi-2", "comms")] {
        router.add_binding(MidiBinding {
            id: id.to_owned(),
            label: None,
            enabled: true,
            device: None,
            matcher: MidiMatcher::Cc {
                channel: 0,
                controller: 3,
            },
            action: MidiAction::Gain {
                target: target.to_owned(),
                min_db: -60.0,
                max_db: 0.0,
                taper: MidiTaper::Linear,
                takeover: MidiTakeover::Pickup,
            },
        });
    }
    let mut gains = HashMap::new();
    gains.insert("mic".to_owned(), -30.0); // 50%
    gains.insert("comms".to_owned(), -30.0); // 50%
    router.sync_software_state(gains, HashMap::new(), HashMap::new());

    let low = router.handle_message(
        "20:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 3,
            value: 20,
        },
    );
    assert_eq!(low.dispatches, []);

    // Fast sweep past 50% must pick up BOTH bindings, not only the first.
    let high = router.handle_message(
        "20:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 3,
            value: 110,
        },
    );
    assert_eq!(high.dispatches.len(), 2);
}

#[test]
fn dsp_param_binding_is_continuous_and_dispatches_updates() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.add_binding(MidiBinding {
        id: "midi-dsp".to_owned(),
        label: Some("Desktop Bass".to_owned()),
        enabled: true,
        device: None,
        matcher: MidiMatcher::Cc {
            channel: 0,
            controller: 14,
        },
        action: MidiAction::DspParam {
            target: "desktop".to_owned(),
            slot_id: "slot-1".to_owned(),
            param: "band.0.gain_db".to_owned(),
            min: -12.0,
            max: 12.0,
            takeover: MidiTakeover::Pickup,
        },
    });
    let mut dsp_params = HashMap::new();
    dsp_params.insert(
        (
            "desktop".to_owned(),
            "slot-1".to_owned(),
            "band.0.gain_db".to_owned(),
        ),
        0.0,
    );
    router.sync_software_state(HashMap::new(), HashMap::new(), dsp_params);

    // Midpoint (CC 64 ≈ 0.0 dB) picks up immediately and dispatches SetDspParam.
    let mid = router.handle_message(
        "28:0",
        "SZ-MINICONTROL MIDI 1",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 14,
            value: 64,
        },
    );
    assert_eq!(mid.dispatches.len(), 1);
    assert!(matches!(
        mid.dispatches[0],
        MidiDispatch::SetDspParam {
            ref target,
            ref slot_id,
            ref param,
            value,
        } if target == "desktop"
            && slot_id == "slot-1"
            && param == "band.0.gain_db"
            && value.abs() < 0.25
    ));
}

#[test]
fn sync_software_state_keeps_pickup_for_unchanged_targets_and_resets_diverged_ones() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    for (id, cc, target) in [("midi-1", 3, "desktop"), ("midi-2", 4, "comms")] {
        router.add_binding(MidiBinding {
            id: id.to_owned(),
            label: None,
            enabled: true,
            device: None,
            matcher: MidiMatcher::Cc {
                channel: 0,
                controller: cc,
            },
            action: MidiAction::Gain {
                target: target.to_owned(),
                min_db: -60.0,
                max_db: 0.0,
                taper: MidiTaper::Linear,
                takeover: MidiTakeover::Pickup,
            },
        });
    }

    let mut gains = HashMap::new();
    gains.insert("desktop".to_owned(), -30.0);
    gains.insert("comms".to_owned(), -30.0);
    router.sync_software_state(gains, HashMap::new(), HashMap::new());

    // Pick up both faders at midpoint.
    let d1 = router.handle_message(
        "28:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 3,
            value: 64,
        },
    );
    let c1 = router.handle_message(
        "28:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 4,
            value: 64,
        },
    );
    assert_eq!(d1.dispatches.len(), 1);
    assert_eq!(c1.dispatches.len(), 1);
    if let MidiDispatch::SetGain { gain_db, .. } = d1.dispatches[0] {
        router.confirm_gain("desktop", gain_db);
    }
    if let MidiDispatch::SetGain { gain_db, .. } = c1.dispatches[0] {
        router.confirm_gain("comms", gain_db);
    }

    // External sync where desktop matches our confirmed value (e.g. PipeWire Props echo),
    // while comms was externally moved to -6 dB in the GUI.
    let mut next_gains = HashMap::new();
    next_gains.insert("desktop".to_owned(), -60.0 + 60.0 * (64.0 / 127.0));
    next_gains.insert("comms".to_owned(), -6.0);
    let later = Instant::now() + Duration::from_secs(2);
    router.sync_software_state_at(next_gains, HashMap::new(), HashMap::new(), later);

    // Desktop must stay picked up even on a large jump.
    let d2 = router.handle_message(
        "28:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 3,
            value: 100,
        },
    );
    assert_eq!(d2.dispatches.len(), 1);

    // Comms diverged externally, so moving further away from -6 dB must re-engage pickup.
    let c2 = router.handle_message(
        "28:0",
        "Controller",
        MidiMessage::ControlChange {
            channel: 0,
            controller: 4,
            value: 50,
        },
    );
    assert_eq!(c2.dispatches, []);
}

#[test]
fn lagging_snapshot_during_fast_move_keeps_pickup() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.add_binding(MidiBinding {
        id: "midi-1".to_owned(),
        label: None,
        enabled: true,
        device: None,
        matcher: MidiMatcher::Cc {
            channel: 0,
            controller: 3,
        },
        action: MidiAction::Gain {
            target: "desktop".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Pickup,
        },
    });
    let mut gains = HashMap::new();
    gains.insert("desktop".to_owned(), -30.0);
    router.sync_software_state(gains, HashMap::new(), HashMap::new());

    let cc = |value| MidiMessage::ControlChange {
        channel: 0,
        controller: 3,
        value,
    };
    for value in [64, 80, 96] {
        let r = router.handle_message("28:0", "Controller", cc(value));
        let [MidiDispatch::SetGain { gain_db, .. }] = r.dispatches[..] else {
            panic!("expected one SetGain at CC {value}, got {:?}", r.dispatches);
        };
        router.confirm_gain("desktop", gain_db);
    }

    // The PipeWire echo of an older write triggers a resync whose snapshot still shows CC 64.
    let mut stale = HashMap::new();
    stale.insert("desktop".to_owned(), -60.0 + 60.0 * (64.0 / 127.0));
    router.sync_software_state(stale, HashMap::new(), HashMap::new());

    // A big jump (> pickup tolerance, no crossing of the stale value) must still dispatch.
    let r = router.handle_message("28:0", "Controller", cc(120));
    assert_eq!(r.dispatches.len(), 1, "fader lost pickup mid-move");
}

#[test]
fn push_coalesced_dispatch_keeps_latest_continuous_value_and_respects_barriers() {
    let mut out = Vec::new();
    push_coalesced_dispatch(
        &mut out,
        MidiDispatch::SetGain {
            target: "desktop".to_owned(),
            gain_db: -30.0,
        },
    );
    push_coalesced_dispatch(
        &mut out,
        MidiDispatch::SetGain {
            target: "comms".to_owned(),
            gain_db: -12.0,
        },
    );
    push_coalesced_dispatch(
        &mut out,
        MidiDispatch::SetGain {
            target: "desktop".to_owned(),
            gain_db: -6.0,
        },
    );
    push_coalesced_dispatch(
        &mut out,
        MidiDispatch::SetMute {
            target: "desktop".to_owned(),
            action: ToggleAction::Toggle,
        },
    );
    push_coalesced_dispatch(
        &mut out,
        MidiDispatch::SetGain {
            target: "desktop".to_owned(),
            gain_db: -2.0,
        },
    );

    assert_eq!(
        out,
        vec![
            MidiDispatch::SetGain {
                target: "desktop".to_owned(),
                gain_db: -6.0,
            },
            MidiDispatch::SetGain {
                target: "comms".to_owned(),
                gain_db: -12.0,
            },
            MidiDispatch::SetMute {
                target: "desktop".to_owned(),
                action: ToggleAction::Toggle,
            },
            MidiDispatch::SetGain {
                target: "desktop".to_owned(),
                gain_db: -2.0,
            },
        ]
    );
}
