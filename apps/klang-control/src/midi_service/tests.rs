use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use klang_config::{ConfigStore, MidiConfig};
use klang_dsp::builtin;
use klang_protocol::{
    ClientSource, Decibels, DspEffectParams, EventNotification, EventTopic, MidiAction,
    MidiCaptureEvent, MidiControlKind, MidiDetectedControl, MidiInputMode, MidiMatcher, Revision,
};
use serde_json::Value;

use super::capture::CaptureSession;
use super::feedback::MixerSnapshot;
use super::router::MidiRouter;
use super::{MidiServiceState, apply_dsp_param, collect_dsp_param_values, should_resync_event};

fn test_state() -> MidiServiceState {
    let cfg = MidiConfig::default();
    MidiServiceState {
        store: ConfigStore::new(PathBuf::from("/nonexistent/klang-control-test")),
        config_load_failed: false,
        router: MidiRouter::from_config(&cfg),
        enabled_ports: Vec::new(),
        discovered_ports: Vec::new(),
        transport: None,
        available: false,
        last_input: None,
        dsp_slots: HashMap::new(),
        capture: None,
        discovered: Vec::new(),
        last_capture: None,
        capture_seq: 0,
        mixer: MixerSnapshot::default(),
        sent_feedback: HashMap::new(),
        own_events: HashMap::new(),
    }
}

fn event(topic: EventTopic, source: ClientSource) -> EventNotification {
    EventNotification {
        revision: Revision(1),
        topic,
        source,
        payload: Value::Null,
    }
}

#[test]
fn midi_learn_cancels_active_surface_capture() {
    let mut state = test_state();
    state.capture = Some(CaptureSession::new(
        "surface".to_owned(),
        Some("fader".to_owned()),
        HashSet::new(),
    ));
    state.discovered = vec!["fader".to_owned()];
    state.last_capture = Some(MidiCaptureEvent {
        seq: 1,
        surface_id: "surface".to_owned(),
        control_id: "fader".to_owned(),
        detected: MidiDetectedControl {
            matcher: MidiMatcher::Cc {
                channel: 0,
                controller: 7,
            },
            kind: MidiControlKind::Fader,
            input: MidiInputMode::Absolute,
        },
    });

    state
        .begin_learn(None, Some(MidiAction::Undo))
        .expect("learn with an action should start");
    assert!(state.capture.is_none());
    assert_eq!(state.discovered.len(), 0);
    assert!(state.last_capture.is_none());
    assert!(state.router.learning_state().is_some());
}

#[test]
fn failed_midi_learn_keeps_active_surface_capture() {
    let mut state = test_state();
    state.capture = Some(CaptureSession::new(
        "surface".to_owned(),
        Some("fader".to_owned()),
        HashSet::new(),
    ));
    assert!(
        state
            .begin_learn(Some("missing-binding".to_owned()), None)
            .is_err()
    );
    assert!(state.capture.is_some());
}

#[test]
fn resync_skips_only_own_echoed_dispatches_but_not_desktop_profile_changes() {
    let mut own_events = HashMap::new();
    own_events.insert(EventTopic::Mixer, 1);
    own_events.insert(EventTopic::History, 1);

    // This service's own fader write emits Mixer + History with source Control.
    assert!(!should_resync_event(
        &event(EventTopic::Mixer, ClientSource::Control),
        &mut own_events
    ));
    assert!(!should_resync_event(
        &event(EventTopic::History, ClientSource::Control),
        &mut own_events
    ));
    assert!(own_events.is_empty());

    // klang-desktop lease changes also use source Control and must resync pickup/feedback.
    assert!(should_resync_event(
        &event(EventTopic::Profile, ClientSource::Control),
        &mut own_events
    ));
    // Another client's mixer change is never filtered.
    assert!(should_resync_event(
        &event(EventTopic::Mixer, ClientSource::Gui),
        &mut own_events
    ));
}

#[test]
fn dsp_param_validation_and_collection_use_builtin_descriptors() {
    let mut effect = DspEffectParams::Compressor {
        threshold_db: Decibels::new(-18.0).unwrap(),
        ratio: 4.0,
        knee_db: 6.0,
        attack_ms: 10.0,
        release_ms: 100.0,
        makeup_db: Decibels::new(0.0).unwrap(),
    };
    assert!(apply_dsp_param(&mut effect, "ratio", 99.0));
    assert!(apply_dsp_param(&mut effect, "attack_ms", 0.001));
    assert!(apply_dsp_param(&mut effect, "release_ms", 99_999.0));
    assert!(!apply_dsp_param(&mut effect, "ratio", f32::NAN));
    assert!(!apply_dsp_param(&mut effect, "not_a_param", 1.0));

    let ratio = builtin::parameter("compressor", "ratio").unwrap();
    let attack = builtin::parameter("compressor", "attack_ms").unwrap();
    let release = builtin::parameter("compressor", "release_ms").unwrap();
    let DspEffectParams::Compressor {
        ratio: applied_ratio,
        attack_ms,
        release_ms,
        ..
    } = &effect
    else {
        panic!("expected compressor");
    };
    assert_eq!(*applied_ratio, ratio.max);
    assert_eq!(*attack_ms, attack.min);
    assert_eq!(*release_ms, release.max);

    let mut values = HashMap::new();
    collect_dsp_param_values("desktop", "slot-1", &effect, &mut values);
    for param in [
        "threshold_db",
        "ratio",
        "knee_db",
        "attack_ms",
        "release_ms",
        "makeup_db",
    ] {
        assert!(
            values.contains_key(&("desktop".to_owned(), "slot-1".to_owned(), param.to_owned())),
            "missing collected parameter {param}"
        );
    }
}
