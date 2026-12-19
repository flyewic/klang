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
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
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
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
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
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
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
            control: None,
            layer: 0,
            input: MidiInputMode::Absolute,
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
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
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
            control: None,
            layer: 0,
            input: MidiInputMode::Absolute,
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
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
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

fn surface_control(
    id: &str,
    kind: klang_protocol::MidiControlKind,
    controller: u8,
    input: MidiInputMode,
) -> klang_protocol::MidiControl {
    klang_protocol::MidiControl {
        id: id.to_owned(),
        label: None,
        kind,
        col: 0,
        row: 0,
        row_span: 1,
        col_span: 1,
        matcher: Some(MidiMatcher::Cc {
            channel: 0,
            controller,
        }),
        confirmed: true,
        input,
        feedback: None,
    }
}

fn cc(controller: u8, value: u8) -> MidiMessage {
    MidiMessage::ControlChange {
        channel: 0,
        controller,
        value,
    }
}

fn surface_router(shift_input: MidiInputMode) -> MidiRouter {
    use klang_protocol::MidiControlKind::{Button, Encoder, Fader};
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.upsert_surface(&MidiSurface {
        id: "s".to_owned(),
        name: "S".to_owned(),
        port_match: None,
        device: Some("Dev".to_owned()),
        shift: Some("shift".to_owned()),
        controls: vec![
            surface_control("fader", Fader, 0, MidiInputMode::Absolute),
            surface_control(
                "enc",
                Encoder,
                16,
                MidiInputMode::Relative {
                    encoding: klang_protocol::MidiRelativeEncoding::TwosComplement,
                },
            ),
            surface_control("mute", Button, 48, MidiInputMode::Latching),
            surface_control("shift", Button, 70, shift_input),
        ],
    });
    let at = |control: &str| MidiControlRef {
        surface: "s".to_owned(),
        control: control.to_owned(),
    };
    let gain = |target: &str| MidiAction::Gain {
        target: target.to_owned(),
        min_db: -60.0,
        max_db: 0.0,
        taper: MidiTaper::Linear,
        takeover: MidiTakeover::Immediate,
    };
    router.assign_control(&at("fader"), 0, Some(gain("mic")));
    router.assign_control(&at("fader"), 1, Some(gain("music")));
    router.assign_control(&at("enc"), 0, Some(gain("comms")));
    router.assign_control(
        &at("mute"),
        0,
        Some(MidiAction::Mute {
            target: "mic".to_owned(),
            mode: MidiButtonMode::Toggle,
        }),
    );
    router
}

fn gain_target(result: &MidiRouteResult) -> Option<&str> {
    result.dispatches.iter().find_map(|d| match d {
        MidiDispatch::SetGain { target, .. } => Some(target.as_str()),
        MidiDispatch::SetPan { .. }
        | MidiDispatch::SetMute { .. }
        | MidiDispatch::SetSolo { .. }
        | MidiDispatch::SetMono { .. }
        | MidiDispatch::SetDspBypass { .. }
        | MidiDispatch::SetDspParam { .. }
        | MidiDispatch::LoadProfile { .. }
        | MidiDispatch::Undo
        | MidiDispatch::Redo => None,
    })
}

#[test]
fn assigned_controls_inherit_matcher_device_and_input() {
    let router = surface_router(MidiInputMode::Absolute);
    let enc = router
        .bindings()
        .iter()
        .find(|b| b.control.as_ref().is_some_and(|r| r.control == "enc"))
        .unwrap();
    assert_eq!(
        enc.matcher,
        MidiMatcher::Cc {
            channel: 0,
            controller: 16
        }
    );
    assert_eq!(enc.device.as_deref(), Some("Dev"));
    assert!(matches!(enc.input, MidiInputMode::Relative { .. }));
    // Re-assigning replaces rather than stacks.
    let mut router = router;
    let at = MidiControlRef {
        surface: "s".to_owned(),
        control: "enc".to_owned(),
    };
    router.assign_control(&at, 0, Some(MidiAction::Undo));
    router.assign_control(&at, 0, Some(MidiAction::Redo));
    let on_enc: Vec<_> = router
        .bindings()
        .iter()
        .filter(|b| b.control.as_ref() == Some(&at))
        .collect();
    assert_eq!(on_enc.len(), 1);
    assert_eq!(on_enc[0].action, MidiAction::Redo);
    router.assign_control(&at, 0, None);
    assert!(
        !router
            .bindings()
            .iter()
            .any(|b| b.control.as_ref() == Some(&at))
    );
}

#[test]
fn relearning_a_control_moves_its_bindings() {
    let mut router = surface_router(MidiInputMode::Absolute);
    let mut surface = router.surfaces()[0].clone();
    if let Some(c) = surface.controls.iter_mut().find(|c| c.id == "fader") {
        c.matcher = Some(MidiMatcher::Cc {
            channel: 1,
            controller: 7,
        });
    }
    router.upsert_surface(&surface);
    let fader_bindings: Vec<_> = router
        .bindings()
        .iter()
        .filter(|b| b.control.as_ref().is_some_and(|r| r.control == "fader"))
        .collect();
    assert_eq!(fader_bindings.len(), 2);
    assert!(fader_bindings.iter().all(|b| b.matcher
        == MidiMatcher::Cc {
            channel: 1,
            controller: 7
        }));
    // Removing the control detaches its bindings instead of deleting them.
    surface.controls.retain(|c| c.id != "fader");
    router.upsert_surface(&surface);
    assert_eq!(router.bindings().len(), 4);
    assert_eq!(
        router
            .bindings()
            .iter()
            .filter(|b| b.control.is_none())
            .count(),
        2
    );
}

#[test]
fn holding_shift_switches_the_fader_to_layer_one() {
    let mut router = surface_router(MidiInputMode::Absolute);
    let base = router.handle_message("1:0", "Dev", cc(0, 64));
    assert_eq!(gain_target(&base), Some("mic"));

    let press = router.handle_message("1:0", "Dev", cc(70, 127));
    assert!(press.layer_changed);
    assert_eq!(press.dispatches.len(), 0);
    assert_eq!(router.layer(), 1);
    let shifted = router.handle_message("1:0", "Dev", cc(0, 80));
    assert_eq!(gain_target(&shifted), Some("music"));
    // Nothing is assigned to the encoder on layer 1.
    assert_eq!(
        router
            .handle_message("1:0", "Dev", cc(16, 1))
            .dispatches
            .len(),
        0
    );

    let release = router.handle_message("1:0", "Dev", cc(70, 0));
    assert!(release.layer_changed);
    assert_eq!(router.layer(), 0);
    // Wrong device: the shift button is ignored and nothing fires.
    let other = router.handle_message("2:0", "Other", cc(70, 127));
    assert!(!other.layer_changed);
    assert_eq!(router.layer(), 0);
}

#[test]
fn latching_shift_toggles_on_every_press() {
    let mut router = surface_router(MidiInputMode::Latching);
    router.handle_message("1:0", "Dev", cc(70, 127));
    assert_eq!(router.layer(), 1);
    router.handle_message("1:0", "Dev", cc(70, 0));
    assert_eq!(router.layer(), 0);
}

#[test]
fn relative_encoder_steps_from_the_current_gain() {
    let mut router = surface_router(MidiInputMode::Absolute);
    let mut gains = HashMap::new();
    gains.insert("comms".to_owned(), -30.0); // 50% on a linear -60..0 range
    router.sync_software_state(gains, HashMap::new(), HashMap::new());
    let up = router.handle_message("1:0", "Dev", cc(16, 3));
    let [MidiDispatch::SetGain { gain_db, .. }] = up.dispatches.as_slice() else {
        panic!("expected one gain dispatch, got {:?}", up.dispatches);
    };
    assert!((gain_db - -28.2).abs() < 0.01, "{gain_db}");
    let down = router.handle_message("1:0", "Dev", cc(16, 127));
    let [
        MidiDispatch::SetGain {
            gain_db: down_db, ..
        },
    ] = down.dispatches.as_slice()
    else {
        panic!("expected one gain dispatch");
    };
    assert!((down_db - -28.8).abs() < 0.01, "{down_db}");
}

#[test]
fn latching_mute_toggles_on_both_on_and_off_messages() {
    let mut router = surface_router(MidiInputMode::Absolute);
    for value in [127, 0, 127] {
        let r = router.handle_message("1:0", "Dev", cc(48, value));
        assert_eq!(
            r.dispatches,
            [MidiDispatch::SetMute {
                target: "mic".to_owned(),
                action: ToggleAction::Toggle,
            }],
            "value {value}"
        );
    }
}

#[test]
fn learning_a_surface_attached_binding_updates_its_control_and_surface_device() {
    use klang_protocol::MidiControlKind::Fader;

    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.upsert_surface(&MidiSurface {
        id: "s".to_owned(),
        name: "S".to_owned(),
        port_match: None,
        device: None,
        shift: None,
        controls: vec![surface_control("fader", Fader, 0, MidiInputMode::Absolute)],
    });
    let at = MidiControlRef {
        surface: "s".to_owned(),
        control: "fader".to_owned(),
    };
    router.assign_control(
        &at,
        0,
        Some(MidiAction::Gain {
            target: "mic".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Immediate,
        }),
    );
    let binding_id = router.bindings()[0].id.clone();
    router.start_learn(Some(binding_id.clone()), None).unwrap();

    // First message seeds the learn baseline; the deliberate move binds controller 7.
    assert!(!router.handle_message("2:0", "New Dev", cc(7, 100)).learned);
    let learned = router.handle_message("2:0", "New Dev", cc(7, 110));
    assert!(learned.learned);

    let expected_matcher = MidiMatcher::Cc {
        channel: 0,
        controller: 7,
    };
    let learned_binding = router
        .bindings()
        .iter()
        .find(|b| b.id == binding_id)
        .unwrap();
    assert_eq!(learned_binding.matcher, expected_matcher);
    assert_eq!(learned_binding.device.as_deref(), Some("New Dev"));
    assert_eq!(learned_binding.control.as_ref(), Some(&at));
    let surface = router.surfaces().iter().find(|s| s.id == "s").unwrap();
    let control = surface.control("fader").unwrap();
    assert_eq!(control.matcher, Some(expected_matcher));
    assert!(control.confirmed);
    assert_eq!(surface.device.as_deref(), Some("New Dev"));

    // Saving the surface again keeps the learned binding attached and consistent.
    let saved = surface.clone();
    router.upsert_surface(&saved);
    let saved_binding = router
        .bindings()
        .iter()
        .find(|b| b.id == binding_id)
        .unwrap();
    assert_eq!(saved_binding.matcher, expected_matcher);
    assert_eq!(saved_binding.control.as_ref(), Some(&at));

    // Attach a sibling binding on layer 1 and re-learn from a different port:
    // both bindings and `surface.device` must update together.
    router.assign_control(
        &at,
        1,
        Some(MidiAction::Gain {
            target: "aux".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Immediate,
        }),
    );
    let sibling_id = router
        .bindings()
        .iter()
        .find(|b| b.id != binding_id && b.control.as_ref() == Some(&at))
        .unwrap()
        .id
        .clone();
    router.start_learn(Some(binding_id), None).unwrap();
    assert!(
        !router
            .handle_message("3:0", "Moved Port", cc(9, 40))
            .learned
    );
    assert!(
        router
            .handle_message("3:0", "Moved Port", cc(9, 60))
            .learned
    );

    let updated_matcher = MidiMatcher::Cc {
        channel: 0,
        controller: 9,
    };
    let sibling = router
        .bindings()
        .iter()
        .find(|b| b.id == sibling_id)
        .unwrap();
    assert_eq!(sibling.matcher, updated_matcher);
    assert_eq!(sibling.device.as_deref(), Some("Moved Port"));
    let updated_surface = router.surfaces().iter().find(|s| s.id == "s").unwrap();
    assert_eq!(updated_surface.device.as_deref(), Some("Moved Port"));
}

#[test]
fn finish_learn_changing_surface_device_updates_all_surface_controls() {
    use klang_protocol::MidiControlKind::Fader;

    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.upsert_surface(&MidiSurface {
        id: "s".to_owned(),
        name: "S".to_owned(),
        port_match: None,
        device: Some("Old Port".to_owned()),
        shift: None,
        controls: vec![
            surface_control("fader1", Fader, 1, MidiInputMode::Absolute),
            surface_control("fader2", Fader, 2, MidiInputMode::Absolute),
        ],
    });
    let fader1 = MidiControlRef {
        surface: "s".to_owned(),
        control: "fader1".to_owned(),
    };
    let fader2 = MidiControlRef {
        surface: "s".to_owned(),
        control: "fader2".to_owned(),
    };
    router.assign_control(
        &fader1,
        0,
        Some(MidiAction::Gain {
            target: "mic".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Immediate,
        }),
    );
    router.assign_control(
        &fader2,
        0,
        Some(MidiAction::Gain {
            target: "aux".to_owned(),
            min_db: -60.0,
            max_db: 0.0,
            taper: MidiTaper::Linear,
            takeover: MidiTakeover::Pickup,
        }),
    );
    let fader1_id = router
        .bindings()
        .iter()
        .find(|b| b.control.as_ref() == Some(&fader1))
        .unwrap()
        .id
        .clone();
    let fader2_id = router
        .bindings()
        .iter()
        .find(|b| b.control.as_ref() == Some(&fader2))
        .unwrap()
        .id
        .clone();

    // Pick up `fader2` on `Old Port` so it enters `picked_up`.
    let mut gains = HashMap::new();
    gains.insert("aux".to_owned(), -30.0); // 50% of -60..0
    router.sync_software_state(gains, HashMap::new(), HashMap::new());
    let picked = router.handle_message("1:0", "Old Port", cc(2, 64));
    assert_eq!(picked.dispatches.len(), 1);
    assert!(router.picked_up.contains_key(&fader2_id));

    // Re-learning `fader1` on `New Port` moves `surface.device` and must also update `fader2`.
    router.start_learn(Some(fader1_id), None).unwrap();
    assert!(!router.handle_message("2:0", "New Port", cc(11, 20)).learned);
    assert!(router.handle_message("2:0", "New Port", cc(11, 40)).learned);

    let fader2_binding = router
        .bindings()
        .iter()
        .find(|b| b.id == fader2_id)
        .unwrap();
    assert_eq!(fader2_binding.device.as_deref(), Some("New Port"));
    assert_eq!(
        fader2_binding.matcher,
        MidiMatcher::Cc {
            channel: 0,
            controller: 2,
        }
    );
    assert!(!router.picked_up.contains_key(&fader2_id));
}

#[test]
fn router_config_roundtrips_surface_descriptions() {
    let mut cfg = MidiConfig::default();
    cfg.surfaces.push(klang_config::MidiSurfaceConfig {
        id: "desk".to_owned(),
        name: "Desk".to_owned(),
        description: Some("Studio controller".to_owned()),
        port_match: None,
        device: Some("Desk MIDI".to_owned()),
        shift: None,
        controls: Vec::new(),
    });
    let router = MidiRouter::from_config(&cfg);
    assert_eq!(
        router.surface_description("desk"),
        Some("Studio controller")
    );
    let saved = router.to_config(&[]);
    assert_eq!(
        saved.surfaces[0].description.as_deref(),
        Some("Studio controller")
    );
}

#[test]
fn idle_deadband_exempts_endpoints_and_fader_min_maps_to_silence_floor() {
    let mut router = MidiRouter::from_config(&MidiConfig::default());
    router.set_idle_deadband(2);
    router.add_binding(MidiBinding {
        id: "fader".to_owned(),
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
            max_db: 12.0,
            taper: MidiTaper::AudioDb,
            takeover: MidiTakeover::Immediate,
        },
        control: None,
        layer: 0,
        input: MidiInputMode::Absolute,
    });

    // Establish baseline at 126, go idle, then move 1 tick to endpoint 127.
    drop(router.handle_message("1:0", "Board", cc(3, 126)));
    router.mark_all_idle();
    let max_res = router.handle_message("1:0", "Board", cc(3, 127));
    assert!(!max_res.suppressed_jitter);
    assert_eq!(
        max_res.dispatches,
        vec![MidiDispatch::SetGain {
            target: "desktop".to_owned(),
            gain_db: 12.0,
        }]
    );

    // Repeated identical endpoint while idle stays filtered.
    router.mark_all_idle();
    let repeat_max = router.handle_message("1:0", "Board", cc(3, 127));
    assert!(repeat_max.suppressed_jitter);
    assert_eq!(repeat_max.dispatches, Vec::new());

    // Move to 1, go idle, then move 1 tick to endpoint 0 -> maps to true silence (-120 dB).
    drop(router.handle_message("1:0", "Board", cc(3, 1)));
    router.mark_all_idle();
    let min_res = router.handle_message("1:0", "Board", cc(3, 0));
    assert!(!min_res.suppressed_jitter);
    assert_eq!(
        min_res.dispatches,
        vec![MidiDispatch::SetGain {
            target: "desktop".to_owned(),
            gain_db: klang_protocol::Decibels::MIN_FLOOR.get(),
        }]
    );
}
