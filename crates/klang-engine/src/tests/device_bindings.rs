//! Headless integration tests for `[devices.<alias>]` hardware bindings, fallback hotplug
//! reconciliation, and per-device DSP chains (issue #46).

use std::sync::{Arc, Mutex};

use klang_config::ConfigStore;
use klang_protocol::{
    ClientSource, CreateVirtualParams, Decibels, DeviceBindingInfo, DspEffectParams, DspSlot,
    LinkInfo, NodeId, NodeInfo, RemoveDeviceBindingParams, SetDeviceBindingParams, SetGainParams,
    SetSendParams, SettingsImportMode, SettingsImportParams, SettingsImportResult,
    TargetNodeParams, ToggleAction, VirtualNodeKind, methods::method,
};
use klang_pw::{
    AudioProcessor, GraphSnapshot, LinkId as PwLinkId, MediaClass, MockPipeWire,
    NodeId as PwNodeId, PipeWireBackend, Result as PwResult, VirtualNodeKind as PwVirtualKind,
    VirtualNodeSpec,
};
use serde_json::{Value, json};

use super::call_ok;
use crate::KlangEngine;

/// Test wrapper allowing hotplug mutations on `MockPipeWire` while owned by `KlangEngine`.
#[derive(Debug, Clone)]
pub(super) struct SharedMockPw(Arc<Mutex<MockPipeWire>>);

impl SharedMockPw {
    pub(super) fn new(mock: MockPipeWire) -> Self {
        Self(Arc::new(Mutex::new(mock)))
    }

    pub(super) fn with_mut<R>(&self, f: impl FnOnce(&mut MockPipeWire) -> R) -> R {
        let mut guard = self.0.lock().unwrap();
        f(&mut guard)
    }
}

impl PipeWireBackend for SharedMockPw {
    fn snapshot(&self) -> PwResult<GraphSnapshot> {
        self.0.lock().unwrap().snapshot()
    }
    fn create_virtual_node(&mut self, spec: &VirtualNodeSpec) -> PwResult<PwNodeId> {
        self.0.lock().unwrap().create_virtual_node(spec)
    }
    fn destroy_virtual_node(&mut self, id: PwNodeId) -> PwResult<()> {
        self.0.lock().unwrap().destroy_virtual_node(id)
    }
    fn link_nodes(
        &mut self,
        output_node: PwNodeId,
        input_node: PwNodeId,
    ) -> PwResult<Vec<PwLinkId>> {
        self.0.lock().unwrap().link_nodes(output_node, input_node)
    }
    fn unlink_nodes(&mut self, output_node: PwNodeId, input_node: PwNodeId) -> PwResult<()> {
        self.0.lock().unwrap().unlink_nodes(output_node, input_node)
    }
    fn destroy_link(&mut self, id: PwLinkId) -> PwResult<()> {
        self.0.lock().unwrap().destroy_link(id)
    }
    fn set_stream_target_object(
        &mut self,
        stream_node: PwNodeId,
        target_object: Option<&str>,
    ) -> PwResult<()> {
        self.0
            .lock()
            .unwrap()
            .set_stream_target_object(stream_node, target_object)
    }
    fn set_default_node(&mut self, kind: PwVirtualKind, node_id: PwNodeId) -> PwResult<()> {
        self.0.lock().unwrap().set_default_node(kind, node_id)
    }
    fn set_node_volume(
        &mut self,
        node_id: PwNodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
    ) -> PwResult<()> {
        self.0
            .lock()
            .unwrap()
            .set_node_volume(node_id, gain_db, muted)
    }
    fn attach_audio_processor(
        &mut self,
        node_id: PwNodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> PwResult<()> {
        self.0
            .lock()
            .unwrap()
            .attach_audio_processor(node_id, processor)
    }
    fn attach_device_processor(
        &mut self,
        device: PwNodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> PwResult<()> {
        self.0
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
        self.0.lock().unwrap().pump_audio(node_id, left, right)
    }
    fn is_live(&self) -> bool {
        false
    }
}

fn has_link(engine: &mut KlangEngine, out_id: NodeId, in_id: NodeId) -> bool {
    let links: Vec<LinkInfo> = call_ok(
        engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        Value::Null,
    );
    links
        .iter()
        .any(|l| l.output_node == out_id && l.input_node == in_id)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end hotplug unplug/fallback/replug integration test"
)]
fn device_bindings_route_sends_fallback_on_unplug_and_restore_on_replug() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());

    let mut mock = MockPipeWire::seeded_desktop();
    let speakers_id = mock.add_hardware_node(
        "alsa_output.desk-speakers",
        "Desk Speakers",
        MediaClass::AudioSink,
        2,
    );
    let headset_id = mock.add_hardware_node(
        "bluez_output.AA_BB_CC_DD_EE_FF.1",
        "BT Headset",
        MediaClass::AudioSink,
        2,
    );
    let shared = SharedMockPw(Arc::new(Mutex::new(mock)));

    let mut engine = KlangEngine::new(Box::new(shared.clone()), store);

    // Bind `speakers` and `headset` (with fallback to `speakers` and a -12 dB limiter).
    let speakers_info: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "speakers".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: Some("alsa_output.desk-*".to_owned()),
            device_serial: None,
            bluetooth_address: None,
            description: None,
            fallback: Vec::new(),
            dsp_chain: None,
        }),
    );
    assert_eq!(speakers_info.matched_node_id, Some(NodeId(speakers_id.0)));
    assert!(!speakers_info.using_fallback);

    let headset_info: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "headset".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: Some("bluez_output.*".to_owned()),
            device_serial: None,
            bluetooth_address: None,
            description: None,
            fallback: vec!["speakers".to_owned()],
            dsp_chain: Some(vec![DspSlot {
                slot_id: "headset-lim".to_owned(),
                bypassed: false,
                effect: DspEffectParams::Limiter {
                    ceiling_db: Decibels::new(-12.0).unwrap(),
                    release_ms: 50.0,
                },
            }]),
        }),
    );
    assert_eq!(headset_info.matched_node_id, Some(NodeId(headset_id.0)));
    assert!(!headset_info.using_fallback);

    // Updating `headset` with `dsp_chain: None` must preserve its existing DSP chain.
    let headset_updated: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "headset".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: Some("bluez_output.*".to_owned()),
            device_serial: None,
            bluetooth_address: None,
            description: Some("BT Headset".to_owned()),
            fallback: vec!["speakers".to_owned()],
            dsp_chain: None,
        }),
    );
    assert_eq!(headset_updated.dsp_chain.len(), 1);
    assert_eq!(headset_updated.dsp_chain[0].slot_id, "headset-lim");

    // `graph.list_nodes`, `dsp.get_chain`, and `mixer.set_gain` all see `[devices.<alias>]`.
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    let hs_node = nodes
        .iter()
        .find(|n| n.id == NodeId(headset_id.0))
        .expect("headset node present");
    assert_eq!(hs_node.dsp_chain.len(), 1);
    assert_eq!(hs_node.dsp_chain[0].slot_id, "headset-lim");

    let hs_chain: Vec<DspSlot> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        json!(TargetNodeParams {
            target: "headset".to_owned(),
        }),
    );
    assert_eq!(hs_chain.len(), 1);

    let _gain_res: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        json!(SetGainParams {
            target: "headset".to_owned(),
            gain_db: Decibels::new(-3.0).unwrap(),
        }),
    );

    // Create virtual sink `game` and send it to logical alias `headset`.
    let game: klang_protocol::VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "game".to_owned(),
            label: "Game".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let game_id = game.node_id.unwrap();

    let _send_res: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_SEND,
        json!(SetSendParams {
            source: "game".to_owned(),
            destination: "headset".to_owned(),
            action: ToggleAction::Enable,
            gain_db: Some(Decibels::ZERO),
        }),
    );
    assert!(has_link(&mut engine, game_id, NodeId(headset_id.0)));
    assert!(!has_link(&mut engine, game_id, NodeId(speakers_id.0)));

    // Verify `headset`'s per-device limiter DSP is active on `headset_id`.
    let mut left = vec![0.9_f32; 256];
    let mut right = vec![0.9_f32; 256];
    for _ in 0..10 {
        left.fill(0.9);
        right.fill(0.9);
        engine
            .pump_mock_audio(NodeId(headset_id.0), &mut left, &mut right)
            .unwrap();
    }
    let peak = left.iter().copied().fold(0.0_f32, |a, b| a.max(b.abs()));
    assert!(
        peak < 0.35,
        "expected -12 dB limiter to clamp peak, got {peak}"
    );

    // Simulate unplugging the Bluetooth headset.
    shared.with_mut(|pw| {
        pw.remove_node(headset_id);
    });
    engine.reconcile_streams().unwrap();

    let list_after_unplug: Vec<DeviceBindingInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_LIST,
        Value::Null,
    );
    let hs = list_after_unplug
        .iter()
        .find(|d| d.alias == "headset")
        .unwrap();
    assert_eq!(hs.matched_node_id, None);
    assert_eq!(hs.resolved_node_id, Some(NodeId(speakers_id.0)));
    assert!(hs.using_fallback);
    assert!(has_link(&mut engine, game_id, NodeId(speakers_id.0)));

    // Simulate reconnecting the Bluetooth headset under a brand-new PipeWire NodeId.
    let new_headset_id = shared.with_mut(|pw| {
        pw.add_hardware_node(
            "bluez_output.AA_BB_CC_DD_EE_FF.1",
            "BT Headset",
            MediaClass::AudioSink,
            2,
        )
    });
    assert_ne!(new_headset_id, headset_id);
    engine.reconcile_streams().unwrap();

    assert!(has_link(&mut engine, game_id, NodeId(new_headset_id.0)));
    assert!(!has_link(&mut engine, game_id, NodeId(speakers_id.0)));

    // Remove the `headset` binding cleanly.
    let _removed: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_REMOVE,
        json!(RemoveDeviceBindingParams {
            alias: "headset".to_owned(),
        }),
    );
    let after_remove: Vec<DeviceBindingInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_LIST,
        Value::Null,
    );
    assert_eq!(after_remove.len(), 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end kind filter, shared fallback, and config replace test"
)]
fn dual_direction_kind_filter_and_shared_fallback_preserve_sibling_send() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());

    let mut mock = MockPipeWire::seeded_desktop();
    let speakers_id = mock.add_hardware_node(
        "alsa_output.desk-speakers",
        "Desk Speakers",
        MediaClass::AudioSink,
        2,
    );
    let bt_source_id = mock.add_hardware_node(
        "bluez_input.AA_BB_CC_DD_EE_FF.0",
        "Combo Headset",
        MediaClass::AudioSource,
        1,
    );
    let bt_sink_id = mock.add_hardware_node(
        "bluez_output.AA_BB_CC_DD_EE_FF.1",
        "Combo Headset",
        MediaClass::AudioSink,
        2,
    );
    let shared = SharedMockPw(Arc::new(Mutex::new(mock)));
    let mut engine = KlangEngine::new(Box::new(shared.clone()), store);

    let _speakers_binding: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "speakers".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: Some("alsa_output.desk-*".to_owned()),
            device_serial: None,
            bluetooth_address: None,
            description: None,
            fallback: Vec::new(),
            dsp_chain: None,
        }),
    );

    // Same description on both sink and source: `kind` disambiguates them.
    let sink_binding: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "headset".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: None,
            device_serial: None,
            bluetooth_address: None,
            description: Some("Combo Headset".to_owned()),
            fallback: vec!["speakers".to_owned()],
            dsp_chain: None,
        }),
    );
    assert_eq!(sink_binding.matched_node_id, Some(NodeId(bt_sink_id.0)));

    let src_binding: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "headset-mic".to_owned(),
            kind: Some(VirtualNodeKind::Source),
            node_name: None,
            device_serial: None,
            bluetooth_address: None,
            description: Some("Combo Headset".to_owned()),
            fallback: Vec::new(),
            dsp_chain: None,
        }),
    );
    assert_eq!(src_binding.matched_node_id, Some(NodeId(bt_source_id.0)));

    // Send `game` to BOTH `headset` and `speakers`. When `headset` unplugs and replugs,
    // the sibling `game -> speakers` link must stay intact.
    let game: klang_protocol::VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "game".to_owned(),
            label: "Game".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let game_id = game.node_id.unwrap();
    for dest in ["headset", "speakers"] {
        let _send_ok: Value = call_ok(
            &mut engine,
            ClientSource::Cli,
            method::MIXER_SET_SEND,
            json!(SetSendParams {
                source: "game".to_owned(),
                destination: dest.to_owned(),
                action: ToggleAction::Enable,
                gain_db: Some(Decibels::ZERO),
            }),
        );
    }
    assert!(has_link(&mut engine, game_id, NodeId(bt_sink_id.0)));
    assert!(has_link(&mut engine, game_id, NodeId(speakers_id.0)));

    // Unplug headset -> both sends resolve to `speakers`.
    shared.with_mut(|pw| pw.remove_node(bt_sink_id));
    engine.reconcile_streams().unwrap();
    assert!(has_link(&mut engine, game_id, NodeId(speakers_id.0)));

    // Replug headset -> `game -> headset` links new sink, AND `game -> speakers` stays linked.
    let replug_sink = shared.with_mut(|pw| {
        pw.add_hardware_node(
            "bluez_output.AA_BB_CC_DD_EE_FF.1",
            "Combo Headset",
            MediaClass::AudioSink,
            2,
        )
    });
    engine.reconcile_streams().unwrap();
    assert!(has_link(&mut engine, game_id, NodeId(replug_sink.0)));
    assert!(has_link(&mut engine, game_id, NodeId(speakers_id.0)));

    // `config.import` in Replace mode with no `devices` section clears `devices.toml`.
    let import_res: SettingsImportResult = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_IMPORT,
        json!(SettingsImportParams {
            toml: "version = 1\n".to_owned(),
            mode: SettingsImportMode::Replace,
            reload_active_profile: false,
        }),
    );
    assert!(import_res.devices_updated);
    let after_replace: Vec<DeviceBindingInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_LIST,
        Value::Null,
    );
    assert_eq!(after_replace.len(), 0);
}

#[test]
fn devices_profiles_list_and_set_switch_hardware_card_profile() {
    use klang_protocol::{AudioDeviceProfilesInfo, SetDeviceProfileParams};

    let (_dir, mut engine) = super::test_engine();
    let devices: Vec<AudioDeviceProfilesInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_PROFILES_LIST,
        Value::Null,
    );
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].active_profile_index, Some(1));
    assert!(devices[0].profiles.iter().any(|p| p.name == "pro-audio"));

    let dev_id = devices[0].device_id;
    let _res: Value = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_PROFILES_SET,
        json!(SetDeviceProfileParams {
            device_id: dev_id,
            profile_index: 2,
        }),
    );

    let updated: Vec<AudioDeviceProfilesInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_PROFILES_LIST,
        Value::Null,
    );
    assert_eq!(updated[0].active_profile_index, Some(2));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end test verifying -12 dB trim, lock-free -6 dB update, and unity collapse"
)]
fn non_unity_send_applies_rt_gain_trim_and_collapses_at_unity() {
    use klang_protocol::{CreateVirtualParams, Decibels, LinkInfo, NodeInfo, ToggleAction};

    let (_dir, mut engine) = super::test_engine();
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "music".to_owned(),
            label: "Music".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );

    // Enable a -12 dB send to headphones -> spawns hidden trim node `klang.send.music.*`.
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_SEND,
        json!(SetSendParams {
            source: "music".to_owned(),
            destination: "alsa_output.usb-headphones".to_owned(),
            action: ToggleAction::Enable,
            gain_db: Some(Decibels::new(-12.0).unwrap()),
        }),
    );
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    let trim_node = nodes
        .iter()
        .find(|n| n.name.starts_with("klang.send.music."))
        .expect("non-unity send should create a trim node");

    let mut l = [1.0_f32; 256];
    let mut r = [1.0_f32; 256];
    engine
        .pump_mock_audio(trim_node.id, &mut l, &mut r)
        .unwrap();
    // -12 dB ~= 0.251 linear.
    assert!(
        (l[255] - 0.251).abs() < 0.02,
        "expected ~0.251 (-12 dB), got {}",
        l[255]
    );

    // Update send to -6 dB in-place -> same trim node, gain updated lock-free.
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_SEND,
        json!(SetSendParams {
            source: "music".to_owned(),
            destination: "alsa_output.usb-headphones".to_owned(),
            action: ToggleAction::Enable,
            gain_db: Some(Decibels::new(-6.0).unwrap()),
        }),
    );
    let mut l2 = [1.0_f32; 2048];
    let mut r2 = [1.0_f32; 2048];
    engine
        .pump_mock_audio(trim_node.id, &mut l2, &mut r2)
        .unwrap();
    assert!(
        (l2[2047] - 0.501).abs() < 0.03,
        "expected ~0.501 (-6 dB), got {}",
        l2[2047]
    );

    // Set send back to unity (0 dB) -> trim node destroyed and direct link created.
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_SEND,
        json!(SetSendParams {
            source: "music".to_owned(),
            destination: "alsa_output.usb-headphones".to_owned(),
            action: ToggleAction::Enable,
            gain_db: Some(Decibels::ZERO),
        }),
    );
    let nodes_after: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    assert!(
        !nodes_after
            .iter()
            .any(|n| n.name.starts_with("klang.send."))
    );
    let links: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        Value::Null,
    );
    let music_id = nodes_after
        .iter()
        .find(|n| n.name == "klang.sink.music")
        .unwrap()
        .id;
    let hp_id = nodes_after
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;
    assert!(
        links
            .iter()
            .any(|link| link.output_node == music_id && link.input_node == hp_id)
    );
}

#[test]
fn empty_device_fx_override_survives_unplug_for_description_binding() {
    const DEVICE_NAME: &str = "bluez_output.AA_BB_CC_DD_EE_FF.1";
    const DESCRIPTION: &str = "Hotplug USB DAC";

    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let mut mock = MockPipeWire::seeded_desktop();
    let device_id = mock.add_hardware_node(DEVICE_NAME, DESCRIPTION, MediaClass::AudioSink, 2);
    let shared = SharedMockPw(Arc::new(Mutex::new(mock)));
    let mut engine = KlangEngine::new(Box::new(shared.clone()), store);

    let binding: DeviceBindingInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::DEVICES_SET,
        json!(SetDeviceBindingParams {
            alias: "dac".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: None,
            device_serial: None,
            bluetooth_address: None,
            description: Some(DESCRIPTION.to_owned()),
            fallback: Vec::new(),
            dsp_chain: Some(vec![DspSlot {
                slot_id: "dac-lim".to_owned(),
                bypassed: false,
                effect: DspEffectParams::Limiter {
                    ceiling_db: Decibels::new(-9.0).unwrap(),
                    release_ms: 40.0,
                },
            }]),
        }),
    );
    assert_eq!(binding.matched_node_id, Some(NodeId(device_id.0)));
    let nodes_with_chain: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    assert_eq!(
        nodes_with_chain
            .iter()
            .find(|n| n.id == NodeId(device_id.0))
            .unwrap()
            .dsp_chain
            .len(),
        1
    );

    // Remove the last slot -> explicit empty profile override for this device.
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::DSP_REMOVE_EFFECT,
        json!({ "target": DEVICE_NAME, "slot_id": "dac-lim" }),
    );
    let nodes_after_remove: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    assert_eq!(
        nodes_after_remove
            .iter()
            .find(|n| n.id == NodeId(device_id.0))
            .unwrap()
            .dsp_chain,
        []
    );

    // Unplug, run a mutation (which prunes empty chains), then replug.
    shared.with_mut(|pw| pw.remove_node(device_id));
    engine.reconcile_streams().unwrap();
    call_ok::<Value>(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: "dummy".to_owned(),
            label: "Dummy".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
    let new_id = shared
        .with_mut(|pw| pw.add_hardware_node(DEVICE_NAME, DESCRIPTION, MediaClass::AudioSink, 2));
    engine.reconcile_streams().unwrap();
    let nodes_after_replug: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        Value::Null,
    );
    let replugged = nodes_after_replug
        .iter()
        .find(|n| n.id == NodeId(new_id.0))
        .unwrap();
    assert_eq!(
        replugged.dsp_chain,
        [],
        "explicit empty override must keep suppressing the devices.toml chain after unplug"
    );
}
