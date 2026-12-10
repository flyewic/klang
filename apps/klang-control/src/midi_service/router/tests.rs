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
