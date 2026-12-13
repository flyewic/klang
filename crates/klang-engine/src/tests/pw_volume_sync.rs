//! Tests for live PipeWire `Props` volume/mute sync on virtual sinks, including
//! late echo suppression during fast fader sweeps and `EventTopic::Mixer` emission
//! for genuine external edits (e.g. `wpctl`, media keys, `pavucontrol`).

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use klang_config::{ConfigStore, ProfileConfig, VirtualNodeConfig, VirtualNodeKindConfig};
use klang_protocol::{
    ClientSource, CreateVirtualParams, DaemonSnapshot, Decibels, EventTopic, ProfileNameParams,
    SetGainParams, ToggleAction, ToggleTargetParams, VirtualNodeKind, methods::method,
};
use klang_pw::{
    AudioProcessor, GraphSnapshot, LinkId as PwLinkId, MockPipeWire, NodeId as PwNodeId,
    PipeWireBackend, Result as PwResult, VirtualNodeKind as PwVirtualKind, VirtualNodeSpec,
};
use serde_json::Value;

use super::call_ok;
use crate::KlangEngine;
use crate::engine::PW_ECHO_WINDOW;

/// `MockPipeWire` wrapper that reports `is_live() == true` and can defer `set_node_volume`
/// writes so tests can deterministically reproduce stale or out-of-order PipeWire `Props` echoes.
#[derive(Debug)]
struct LiveMockBackend {
    inner: Arc<Mutex<MockPipeWire>>,
    defer_volume_writes: Arc<AtomicBool>,
}

impl PipeWireBackend for LiveMockBackend {
    fn snapshot(&self) -> PwResult<GraphSnapshot> {
        self.inner.lock().unwrap().snapshot()
    }

    fn create_virtual_node(&mut self, spec: &VirtualNodeSpec) -> PwResult<PwNodeId> {
        self.inner.lock().unwrap().create_virtual_node(spec)
    }

    fn destroy_virtual_node(&mut self, id: PwNodeId) -> PwResult<()> {
        self.inner.lock().unwrap().destroy_virtual_node(id)
    }

    fn link_nodes(
        &mut self,
        output_node: PwNodeId,
        input_node: PwNodeId,
    ) -> PwResult<Vec<PwLinkId>> {
        self.inner
            .lock()
            .unwrap()
            .link_nodes(output_node, input_node)
    }

    fn unlink_nodes(&mut self, output_node: PwNodeId, input_node: PwNodeId) -> PwResult<()> {
        self.inner
            .lock()
            .unwrap()
            .unlink_nodes(output_node, input_node)
    }

    fn destroy_link(&mut self, id: PwLinkId) -> PwResult<()> {
        self.inner.lock().unwrap().destroy_link(id)
    }

    fn set_stream_target_object(
        &mut self,
        stream_node: PwNodeId,
        target_object: Option<&str>,
    ) -> PwResult<()> {
        self.inner
            .lock()
            .unwrap()
            .set_stream_target_object(stream_node, target_object)
    }

    fn set_default_node(&mut self, kind: PwVirtualKind, node_id: PwNodeId) -> PwResult<()> {
        self.inner.lock().unwrap().set_default_node(kind, node_id)
    }

    fn set_node_volume(
        &mut self,
        node_id: PwNodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
    ) -> PwResult<()> {
        if self.defer_volume_writes.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.inner
            .lock()
            .unwrap()
            .set_node_volume(node_id, gain_db, muted)
    }

    fn attach_audio_processor(
        &mut self,
        node_id: PwNodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> PwResult<()> {
        self.inner
            .lock()
            .unwrap()
            .attach_audio_processor(node_id, processor)
    }

    fn attach_device_processor(
        &mut self,
        device: PwNodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> PwResult<()> {
        self.inner
            .lock()
            .unwrap()
            .attach_device_processor(device, processor)
    }

    fn pump_audio(
        &mut self,
        node_id: PwNodeId,
        left: &mut [f32],
        right: &mut [f32],
    ) -> PwResult<()> {
        self.inner.lock().unwrap().pump_audio(node_id, left, right)
    }

    fn is_live(&self) -> bool {
        true
    }
}

fn live_test_engine() -> (
    tempfile::TempDir,
    KlangEngine,
    Arc<Mutex<MockPipeWire>>,
    Arc<AtomicBool>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let inner = Arc::new(Mutex::new(MockPipeWire::seeded_desktop()));
    let defer = Arc::new(AtomicBool::new(false));
    let backend = Box::new(LiveMockBackend {
        inner: Arc::clone(&inner),
        defer_volume_writes: Arc::clone(&defer),
    });
    let engine = KlangEngine::new(backend, store);
    (dir, engine, inner, defer)
}

fn create_virtual_sink(engine: &mut KlangEngine, id: &str) -> PwNodeId {
    drop(call_ok::<Value>(
        engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    ));
    let snap: DaemonSnapshot = call_ok(
        engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        Value::Null,
    );
    let node_id = snap
        .virtual_nodes
        .iter()
        .find(|n| n.id == id)
        .and_then(|n| n.node_id)
        .expect("virtual sink has a PipeWire node_id");
    PwNodeId(node_id.0)
}

fn virtual_sink_state(engine: &mut KlangEngine, id: &str) -> (f32, bool) {
    let snap: DaemonSnapshot = call_ok(
        engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        Value::Null,
    );
    let node = snap
        .virtual_nodes
        .iter()
        .find(|n| n.id == id)
        .expect("virtual sink exists");
    (node.gain_db.get(), node.muted)
}

#[test]
fn late_pw_volume_echo_during_fader_sweep_does_not_revert_virtual_sink_gain() {
    let (_dir, mut engine, mock, defer) = live_test_engine();
    let pw_id = create_virtual_sink(&mut engine, "music");

    // Simulate PipeWire Props echoes lagging behind a fast MIDI fader sweep.
    defer.store(true, Ordering::Relaxed);
    for db in [-12.0_f32, -10.0, -8.0] {
        drop(call_ok::<Value>(
            &mut engine,
            ClientSource::Cli,
            method::MIXER_SET_GAIN,
            serde_json::to_value(SetGainParams {
                target: "music".to_owned(),
                gain_db: Decibels::new(db).unwrap(),
            })
            .unwrap(),
        ));
    }

    // A late Props echo from the earlier -10.0 dB write lands in PipeWire's graph.
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, Some(-10.0), None)
        .unwrap();

    let (_, echo_events) = engine.reconcile_streams_with_events().unwrap();
    let (gain_after_echo, _) = virtual_sink_state(&mut engine, "music");
    assert!(
        (gain_after_echo - (-8.0)).abs() < 1e-3,
        "late echo must not revert gain from -8.0 dB, got {gain_after_echo}"
    );
    assert!(
        echo_events.iter().all(|e| e.topic != EventTopic::Mixer),
        "ignored echo must not emit a mixer event"
    );

    // PipeWire catches up to the latest write (-8.0 dB).
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, Some(-8.0), None)
        .unwrap();
    let (_, catchup_events) = engine.reconcile_streams_with_events().unwrap();
    assert!(catchup_events.iter().all(|e| e.topic != EventTopic::Mixer));

    // Once caught up, a genuine external wpctl edit to -10.0 dB IS accepted and emits Mixer.
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, Some(-10.0), None)
        .unwrap();
    let (_, ext_events) = engine.reconcile_streams_with_events().unwrap();
    let (gain_after_ext, _) = virtual_sink_state(&mut engine, "music");
    assert!(
        (gain_after_ext - (-10.0)).abs() < 1e-3,
        "external edit after catch-up must apply, got {gain_after_ext}"
    );
    assert!(
        ext_events.iter().any(|e| e.topic == EventTopic::Mixer),
        "external edit must emit a mixer event"
    );
}

#[test]
fn external_pw_volume_and_mute_edits_update_virtual_sink_and_emit_mixer_event() {
    let (_dir, mut engine, mock, _defer) = live_test_engine();
    let pw_id = create_virtual_sink(&mut engine, "game");
    let rev_before = engine.revision();

    // Simulate wpctl / media keys changing volume and mute directly on the PipeWire virtual sink.
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, Some(-4.5), Some(true))
        .unwrap();

    let (_updated, events) = engine.reconcile_streams_with_events().unwrap();
    let (gain, muted) = virtual_sink_state(&mut engine, "game");
    assert!((gain - (-4.5)).abs() < 1e-3, "expected -4.5 dB, got {gain}");
    assert!(
        muted,
        "expected external mute to be pulled into engine state"
    );
    assert!(
        engine.revision() > rev_before,
        "external edit must bump engine revision"
    );

    let mixer_ev = events
        .iter()
        .find(|e| e.topic == EventTopic::Mixer)
        .expect("external Props change must emit EventTopic::Mixer");
    assert_eq!(mixer_ev.payload["action"], "external_pw_volume");
    assert_eq!(mixer_ev.payload["targets"], serde_json::json!(["game"]));
}

#[test]
fn late_pw_mute_echo_does_not_revert_virtual_sink_mute() {
    let (_dir, mut engine, mock, defer) = live_test_engine();
    let pw_id = create_virtual_sink(&mut engine, "comms");

    defer.store(true, Ordering::Relaxed);
    drop(call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_MUTE,
        serde_json::to_value(ToggleTargetParams {
            target: "comms".to_owned(),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    ));

    // PipeWire still reports muted = false because the Props echo hasn't landed yet.
    let (_, stale_events) = engine.reconcile_streams_with_events().unwrap();
    let (_, muted_after_stale) = virtual_sink_state(&mut engine, "comms");
    assert!(
        muted_after_stale,
        "stale unmuted Props must not revert engine mute"
    );
    assert!(stale_events.iter().all(|e| e.topic != EventTopic::Mixer));

    // Once PipeWire catches up to muted = true, a subsequent external unmute is accepted.
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, None, Some(true))
        .unwrap();
    drop(engine.reconcile_streams_with_events().unwrap());

    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, None, Some(false))
        .unwrap();
    let (_, unmute_events) = engine.reconcile_streams_with_events().unwrap();
    let (_, muted_after_ext) = virtual_sink_state(&mut engine, "comms");
    assert!(
        !muted_after_ext,
        "external unmute after catch-up must apply"
    );
    assert!(unmute_events.iter().any(|e| e.topic == EventTopic::Mixer));
}

#[test]
fn profile_loaded_sink_does_not_revert_to_default_pw_props_before_echo() {
    let (dir, mut engine, mock, defer) = live_test_engine();
    let store = ConfigStore::new(dir.path());
    let profile = ProfileConfig {
        virtual_nodes: vec![VirtualNodeConfig {
            id: "music".to_owned(),
            label: "Music".to_owned(),
            kind: VirtualNodeKindConfig::Sink,
            channels: 2,
            color: None,
            gain_db: -9.0,
            pan: 0.0,
            mono: false,
            muted: true,
            solo: false,
            sends: std::collections::BTreeMap::new(),
            dsp_chain: Vec::new(),
        }],
        ..ProfileConfig::default()
    };
    store.save_profile("studio", &profile).unwrap();

    // Defer PipeWire Props writes so the newly created virtual sink stays at 0.0 dB / unmuted.
    defer.store(true, Ordering::Relaxed);
    drop(call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "studio".to_owned(),
        })
        .unwrap(),
    ));

    let (_, events) = engine.reconcile_streams_with_events().unwrap();
    let (gain, muted) = virtual_sink_state(&mut engine, "music");
    assert!(
        (gain - (-9.0)).abs() < 1e-3,
        "stale default 0 dB must not revert profile gain -9.0 dB, got {gain}"
    );
    assert!(muted, "stale default unmuted must not revert profile mute");
    assert!(events.iter().all(|e| e.topic != EventTopic::Mixer));

    // Confirm mock still held default 0 dB / unmuted during that reconcile.
    let snap: DaemonSnapshot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        Value::Null,
    );
    let pw_id = PwNodeId(
        snap.virtual_nodes
            .iter()
            .find(|n| n.id == "music")
            .unwrap()
            .node_id
            .unwrap()
            .0,
    );
    let pw_snap = mock.lock().unwrap().snapshot().unwrap();
    let pw_node = pw_snap.node(pw_id).unwrap();
    assert!((pw_node.gain_db - 0.0).abs() < 1e-3);
    assert!(!pw_node.muted);
}

#[test]
fn sync_pw_write_allows_immediate_external_edit_back_to_previous_gain() {
    let (_dir, mut engine, mock, _defer) = live_test_engine();
    let pw_id = create_virtual_sink(&mut engine, "music");

    // Synchronous PipeWire update: set_node_volume updates GraphSnapshot immediately.
    drop(call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        serde_json::to_value(SetGainParams {
            target: "music".to_owned(),
            gain_db: Decibels::new(-10.0).unwrap(),
        })
        .unwrap(),
    ));

    // External wpctl immediately moves the sink back to 0.0 dB (the pre-write value).
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, Some(0.0), None)
        .unwrap();

    let (_, events) = engine.reconcile_streams_with_events().unwrap();
    let (gain, _) = virtual_sink_state(&mut engine, "music");
    assert!(
        (gain - 0.0).abs() < 1e-3,
        "external edit back to 0.0 dB after sync write must apply, got {gain}"
    );
    assert!(events.iter().any(|e| e.topic == EventTopic::Mixer));
}

#[test]
fn rapid_mute_double_toggle_ignores_late_echo_of_first_toggle() {
    let (_dir, mut engine, mock, defer) = live_test_engine();
    let pw_id = create_virtual_sink(&mut engine, "comms");

    // Toggle false -> true -> false while PipeWire still reports muted = false.
    defer.store(true, Ordering::Relaxed);
    drop(call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_MUTE,
        serde_json::to_value(ToggleTargetParams {
            target: "comms".to_owned(),
            action: ToggleAction::Enable,
        })
        .unwrap(),
    ));
    drop(call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_MUTE,
        serde_json::to_value(ToggleTargetParams {
            target: "comms".to_owned(),
            action: ToggleAction::Disable,
        })
        .unwrap(),
    ));

    // Late echo of toggle 1 (muted = true) lands in PipeWire's graph.
    mock.lock()
        .unwrap()
        .set_node_volume(pw_id, None, Some(true))
        .unwrap();

    let (_, events) = engine.reconcile_streams_with_events().unwrap();
    let (_, muted) = virtual_sink_state(&mut engine, "comms");
    assert!(
        !muted,
        "late muted=true echo from first toggle must not flip sink back to muted"
    );
    assert!(events.iter().all(|e| e.topic != EventTopic::Mixer));
}

#[test]
fn echo_guard_expires_after_pw_echo_window() {
    let (_dir, mut engine, _mock, defer) = live_test_engine();
    let _pw_id = create_virtual_sink(&mut engine, "music");

    defer.store(true, Ordering::Relaxed);
    drop(call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        serde_json::to_value(SetGainParams {
            target: "music".to_owned(),
            gain_db: Decibels::new(-8.0).unwrap(),
        })
        .unwrap(),
    ));

    // PipeWire still sits at 0.0 dB. Within the echo window it is ignored.
    let within_events = engine.sync_virtual_dsp_nodes_at(Instant::now());
    let (gain_within, _) = virtual_sink_state(&mut engine, "music");
    assert!((gain_within - (-8.0)).abs() < 1e-3);
    assert!(within_events.iter().all(|e| e.topic != EventTopic::Mixer));

    // After PW_ECHO_WINDOW elapses, the guard expires and engine resyncs to PipeWire's actual value.
    let expired_at = Instant::now() + PW_ECHO_WINDOW + Duration::from_millis(1);
    let expired_events = engine.sync_virtual_dsp_nodes_at(expired_at);
    let (gain_expired, _) = virtual_sink_state(&mut engine, "music");
    assert!(
        (gain_expired - 0.0).abs() < 1e-3,
        "after echo window expiry, engine should resync to PipeWire's 0.0 dB, got {gain_expired}"
    );
    assert!(expired_events.iter().any(|e| e.topic == EventTopic::Mixer));
}
