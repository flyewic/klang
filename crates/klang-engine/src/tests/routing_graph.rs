//! Integration tests for graph linking, app routing, and routing rules.

use crate::KlangEngine;
use klang_config::ConfigStore;
use klang_protocol::{
    AddRuleParams, AppStreamInfo, AssignAppParams, BatchOperation, BatchParams, ClientSource,
    CreateVirtualParams, DaemonSnapshot, Decibels, EventTopic, LinkInfo, LinkParams, NodeId,
    NodeInfo, PortId, PortPair, RoutingRule, RpcErrorCode, RpcOutcome, RuleMatchField,
    SetClockParams, SetDefaultParams, SetGainParams, SetNodeVolumeParams, StreamDirection,
    ToggleAction, UndoRedoParams, VirtualNodeInfo, VirtualNodeKind, methods::method,
};
use klang_pw::{MediaClass, MockPipeWire, PipeWireBackend as _};

use super::{call, call_ok, test_engine};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end routing, undo, and batch rollback test"
)]
fn assign_app_resolves_hardware_id_and_restores_on_undo_and_batch_rollback() {
    let (_dir, mut engine) = test_engine();
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let headphones_id = nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;
    let speakers_id = nodes
        .iter()
        .find(|n| n.name == "alsa_output.pci-speakers")
        .unwrap()
        .id;
    let apps: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    let discord_id = apps
        .iter()
        .find(|a| a.binary.as_deref() == Some("Discord"))
        .unwrap()
        .node_id;

    let routed = call(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_ASSIGN_APP,
        serde_json::to_value(AssignAppParams {
            app_node_id: discord_id,
            target: speakers_id.to_string(),
            remember: false,
        })
        .unwrap(),
    );
    assert!(matches!(routed.response.outcome, RpcOutcome::Result(_)));

    let apps_after: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    assert_eq!(
        apps_after
            .iter()
            .find(|a| a.node_id == discord_id)
            .unwrap()
            .target_node_id,
        Some(speakers_id)
    );

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let apps_undone: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    assert_eq!(
        apps_undone
            .iter()
            .find(|a| a.node_id == discord_id)
            .unwrap()
            .target_node_id,
        Some(headphones_id)
    );

    let failed = call(
        &mut engine,
        ClientSource::Agent,
        method::HISTORY_BATCH,
        serde_json::to_value(BatchParams {
            label: "route then fail".to_owned(),
            expected_revision: None,
            operations: vec![
                BatchOperation {
                    method: method::ROUTE_ASSIGN_APP.to_owned(),
                    params: serde_json::to_value(AssignAppParams {
                        app_node_id: discord_id,
                        target: speakers_id.to_string(),
                        remember: false,
                    })
                    .unwrap(),
                },
                BatchOperation {
                    method: method::MIXER_SET_GAIN.to_owned(),
                    params: serde_json::to_value(SetGainParams {
                        target: "nonexistent".to_owned(),
                        gain_db: Decibels::ZERO,
                    })
                    .unwrap(),
                },
            ],
        })
        .unwrap(),
    );
    assert!(matches!(failed.response.outcome, RpcOutcome::Error(_)));
    let apps_rolled_back: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    assert_eq!(
        apps_rolled_back
            .iter()
            .find(|a| a.node_id == discord_id)
            .unwrap()
            .target_node_id,
        Some(headphones_id)
    );
}

#[test]
fn routing_rules_auto_route_matching_streams_and_undo_restores_them() {
    let (_dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    let added = call(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_RULES_ADD,
        serde_json::to_value(AddRuleParams {
            match_field: RuleMatchField::Binary,
            pattern: "discord*".to_owned(),
            target: "comms".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(added.response.outcome, RpcOutcome::Result(_)));

    let apps: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    let discord = apps
        .iter()
        .find(|a| a.binary.as_deref() == Some("Discord"))
        .unwrap();
    assert_eq!(discord.target_virtual_id.as_deref(), Some("comms"));

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let apps_after: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    let discord_after = apps_after
        .iter()
        .find(|a| a.binary.as_deref() == Some("Discord"))
        .unwrap();
    assert_eq!(discord_after.target_virtual_id, None);
}

#[test]
fn capture_stream_reports_linked_source_and_explicit_port_pairs_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let mut pw = MockPipeWire::seeded_desktop();
    let mic_id = pw.snapshot().unwrap().default_source.unwrap();
    let obs_capture = pw.add_hardware_node(
        "obs-capture",
        "OBS Capture",
        MediaClass::StreamInputAudio,
        1,
    );
    pw.link_nodes(mic_id, obs_capture).unwrap();

    let mut engine = KlangEngine::new(Box::new(pw), store);
    let apps: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    let obs = apps
        .iter()
        .find(|a| a.node_id == NodeId(obs_capture.0))
        .unwrap();
    assert_eq!(obs.target_node_id, Some(NodeId(mic_id.0)));
    assert_eq!(obs.direction, StreamDirection::StreamIn);

    // Explicit port-to-port linking succeeds for valid ports (e.g. mono mic -> stereo virtual sink FR).
    let vnode: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "tap".to_owned(),
            label: "Tap".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let tap_id = vnode.node_id.unwrap();
    let mic_ports: Vec<klang_protocol::PortInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_PORTS,
        serde_json::json!({ "node_id": NodeId(mic_id.0) }),
    );
    let tap_ports: Vec<klang_protocol::PortInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_PORTS,
        serde_json::json!({ "node_id": tap_id }),
    );
    let mic_out = mic_ports
        .iter()
        .find(|p| p.direction == klang_protocol::PortDirection::Output)
        .unwrap()
        .id;
    let tap_in_fr = tap_ports
        .iter()
        .find(|p| {
            p.direction == klang_protocol::PortDirection::Input
                && p.channel.as_deref() == Some("FR")
        })
        .unwrap()
        .id;

    let created: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LINK,
        serde_json::to_value(LinkParams {
            output_node: NodeId(mic_id.0),
            input_node: tap_id,
            port_pairs: vec![PortPair {
                output_port: mic_out,
                input_port: tap_in_fr,
            }],
        })
        .unwrap(),
    );
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].output_port, mic_out);
    assert_eq!(created[0].input_port, tap_in_fr);

    // Invalid port IDs are still rejected.
    let bad_res = call(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LINK,
        serde_json::to_value(LinkParams {
            output_node: NodeId(mic_id.0),
            input_node: tap_id,
            port_pairs: vec![PortPair {
                output_port: PortId(99_999),
                input_port: tap_in_fr,
            }],
        })
        .unwrap(),
    );
    assert!(matches!(bad_res.response.outcome, RpcOutcome::Error(_)));
}

#[test]
fn system_set_clock_updates_status_and_validates_bounds() {
    let (_dir, mut engine) = test_engine();
    let updated: klang_protocol::AudioStatus = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SET_CLOCK,
        serde_json::to_value(SetClockParams {
            sample_rate: Some(96_000),
            quantum: Some(128),
        })
        .unwrap(),
    );
    assert_eq!(updated.sample_rate, 96_000);
    assert_eq!(updated.quantum, 128);

    // Passing 0 resets to auto defaults (48 kHz / 256 in mock).
    let reset: klang_protocol::AudioStatus = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SET_CLOCK,
        serde_json::to_value(SetClockParams {
            sample_rate: Some(0),
            quantum: Some(0),
        })
        .unwrap(),
    );
    assert_eq!(reset.sample_rate, 48_000);
    assert_eq!(reset.quantum, 256);

    // Out-of-range sample rate is rejected.
    let bad = call(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SET_CLOCK,
        serde_json::to_value(SetClockParams {
            sample_rate: Some(100),
            quantum: None,
        })
        .unwrap(),
    );
    assert!(matches!(
        bad.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers channel count, graph volume sync, rule update, link restore, and node spec change"
)]
fn graph_volume_sync_remember_update_link_restore_and_channel_count() {
    let (_dir, mut engine) = test_engine();

    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let mic = nodes
        .iter()
        .find(|n| n.name == "alsa_input.usb-mic")
        .unwrap();
    assert_eq!(mic.channels, 1);
    let headphones_id = nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;
    let speakers_id = nodes
        .iter()
        .find(|n| n.name == "alsa_output.pci-speakers")
        .unwrap()
        .id;

    let vnode: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let comms_pw_id = vnode.node_id.unwrap();
    call(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LINK,
        serde_json::to_value(LinkParams {
            output_node: comms_pw_id,
            input_node: headphones_id,
            port_pairs: Vec::new(),
        })
        .unwrap(),
    );

    let vol_out = call(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_SET_NODE_VOLUME,
        serde_json::to_value(SetNodeVolumeParams {
            node_id: comms_pw_id,
            gain_db: Some(Decibels::new(-3.0).unwrap()),
            mute: Some(ToggleAction::Enable),
        })
        .unwrap(),
    );
    assert!(matches!(vol_out.response.outcome, RpcOutcome::Result(_)));
    let vol_topics: Vec<EventTopic> = vol_out.events.iter().map(|e| e.topic).collect();
    assert!(vol_topics.contains(&EventTopic::Graph));
    assert!(vol_topics.contains(&EventTopic::Mixer));
    let vlist: Vec<VirtualNodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        serde_json::Value::Null,
    );
    assert!((vlist[0].gain_db.get() - (-3.0)).abs() < 1e-4);
    assert!(vlist[0].muted);

    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_DELETE,
        serde_json::json!({ "id": "comms" }),
    );
    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let vlist_after: Vec<VirtualNodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        serde_json::Value::Null,
    );
    let recreated_id = vlist_after[0].node_id.unwrap();
    let links: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        serde_json::Value::Null,
    );
    assert!(
        links
            .iter()
            .any(|l| l.output_node == recreated_id && l.input_node == headphones_id)
    );

    let apps: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    let discord_id = apps
        .iter()
        .find(|a| a.binary.as_deref() == Some("Discord"))
        .unwrap()
        .node_id;
    let first_assign = call(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_ASSIGN_APP,
        serde_json::to_value(AssignAppParams {
            app_node_id: discord_id,
            target: "comms".to_owned(),
            remember: true,
        })
        .unwrap(),
    );
    assert!(matches!(
        first_assign.response.outcome,
        RpcOutcome::Result(_)
    ));
    let rules_initial: Vec<RoutingRule> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_RULES_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(rules_initial.len(), 1);
    assert_eq!(rules_initial[0].target, "comms");

    let second_assign = call(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_ASSIGN_APP,
        serde_json::to_value(AssignAppParams {
            app_node_id: discord_id,
            target: speakers_id.to_string(),
            remember: true,
        })
        .unwrap(),
    );
    assert!(matches!(
        second_assign.response.outcome,
        RpcOutcome::Result(_)
    ));
    let rules: Vec<RoutingRule> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_RULES_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].target, speakers_id.to_string());
}

#[test]
fn routing_rule_for_sink_does_not_reroute_capture_stream() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let mut pw = MockPipeWire::seeded_desktop();
    let mic_id = pw.snapshot().unwrap().default_source.unwrap();
    let firefox_mic = pw.add_hardware_node(
        "firefox-mic",
        "Firefox Mic",
        MediaClass::StreamInputAudio,
        1,
    );
    // Give the capture stream the same binary as a playback rule.
    pw.link_nodes(mic_id, firefox_mic).unwrap();

    let mut engine = KlangEngine::new(Box::new(pw), store);
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "web".to_owned(),
            label: "Web".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    call(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_RULES_ADD,
        serde_json::to_value(AddRuleParams {
            match_field: RuleMatchField::AppName,
            pattern: "*".to_owned(),
            target: "web".to_owned(),
        })
        .unwrap(),
    );

    let apps: Vec<AppStreamInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_LIST_APPS,
        serde_json::Value::Null,
    );
    let capture = apps
        .iter()
        .find(|a| a.node_id == NodeId(firefox_mic.0))
        .unwrap();
    assert_eq!(capture.target_node_id, Some(NodeId(mic_id.0)));
    assert_eq!(capture.target_virtual_id, None);
}

#[test]
fn snapshot_reports_default_sink_and_source() {
    let (_dir, mut engine) = test_engine();
    let snap: DaemonSnapshot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        serde_json::Value::Null,
    );
    let headphones_id = snap
        .nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;
    let speakers_id = snap
        .nodes
        .iter()
        .find(|n| n.name == "alsa_output.pci-speakers")
        .unwrap()
        .id;
    let mic_id = snap
        .nodes
        .iter()
        .find(|n| n.name == "alsa_input.usb-mic")
        .unwrap()
        .id;
    assert_eq!(snap.default_sink, Some(headphones_id));
    assert_eq!(snap.default_source, Some(mic_id));

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_SET_DEFAULT,
        serde_json::to_value(SetDefaultParams {
            node_id: speakers_id,
            kind: VirtualNodeKind::Sink,
        })
        .unwrap(),
    );
    let updated: DaemonSnapshot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        serde_json::Value::Null,
    );
    assert_eq!(updated.default_sink, Some(speakers_id));
    assert_eq!(updated.default_source, Some(mic_id));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end integration test covering connect, block, profile save, and reload"
)]
fn patchbay_rules_connect_block_and_persist_in_profiles() {
    use klang_protocol::{
        AddPatchbayRuleParams, PatchbayRule, PatchbayRuleAction, ProfileNameParams,
        RemoveRuleParams,
    };

    let (_dir, mut engine) = test_engine();
    let synth: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "synth".to_owned(),
            label: "Synth".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let synth_id = synth.node_id.unwrap();
    let snap: DaemonSnapshot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        serde_json::Value::Null,
    );
    let headphones_id = snap
        .nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;

    // Connect rule linking synth FL -> usb-headphones FL only.
    let connect_rule: PatchbayRule = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_ADD,
        serde_json::to_value(AddPatchbayRuleParams {
            output_node: "synth".to_owned(),
            output_port: Some("FL".to_owned()),
            input_node: "alsa_output.usb-headphones".to_owned(),
            input_port: Some("FL".to_owned()),
            action: PatchbayRuleAction::Connect,
            enabled: true,
        })
        .unwrap(),
    );
    let links: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        serde_json::Value::Null,
    );
    assert_eq!(
        links
            .iter()
            .filter(|l| l.output_node == synth_id && l.input_node == headphones_id)
            .count(),
        1,
        "expected exactly 1 FL->FL link"
    );

    // Save profile, verify rule persists in list.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "patchbay-test".to_owned(),
        })
        .unwrap(),
    );

    // Replace connect rule with block rule; reconcile removes the link.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_REMOVE,
        serde_json::to_value(RemoveRuleParams {
            id: connect_rule.id,
        })
        .unwrap(),
    );
    call_ok::<PatchbayRule>(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_ADD,
        serde_json::to_value(AddPatchbayRuleParams {
            output_node: "synth".to_owned(),
            output_port: None,
            input_node: "alsa_output.usb-headphones".to_owned(),
            input_port: None,
            action: PatchbayRuleAction::Block,
            enabled: true,
        })
        .unwrap(),
    );
    let links_after_block: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        serde_json::Value::Null,
    );
    assert_eq!(
        links_after_block
            .iter()
            .filter(|l| l.output_node == synth_id && l.input_node == headphones_id)
            .count(),
        0
    );

    // Reload saved profile -> restores connect rule and re-creates the link.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "patchbay-test".to_owned(),
        })
        .unwrap(),
    );
    let listed: Vec<PatchbayRule> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].action, PatchbayRuleAction::Connect);
    let links_restored: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        serde_json::Value::Null,
    );
    assert_eq!(
        links_restored
            .iter()
            .filter(|l| l.output_node == synth_id && l.input_node == headphones_id)
            .count(),
        1
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end patchbay rule teardown across profile switches and undo/redo"
)]
fn patchbay_connect_rules_tear_down_links_on_profile_switch_and_undo() {
    use klang_protocol::{
        AddPatchbayRuleParams, PatchbayRule, PatchbayRuleAction, ProfileNameParams,
    };

    let (_dir, mut engine) = test_engine();
    let synth: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "synth".to_owned(),
            label: "Synth".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let synth_id = synth.node_id.unwrap();
    let snap: DaemonSnapshot = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_SNAPSHOT,
        serde_json::Value::Null,
    );
    let headphones_id = snap
        .nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;

    let rule: PatchbayRule = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_ADD,
        serde_json::to_value(AddPatchbayRuleParams {
            output_node: "synth".to_owned(),
            output_port: Some("FL".to_owned()),
            input_node: "alsa_output.usb-headphones".to_owned(),
            input_port: Some("FL".to_owned()),
            action: PatchbayRuleAction::Connect,
            enabled: true,
        })
        .unwrap(),
    );
    let count_links = |eng: &mut KlangEngine| -> usize {
        let links: Vec<LinkInfo> = call_ok(
            eng,
            ClientSource::Cli,
            method::GRAPH_LIST_LINKS,
            serde_json::Value::Null,
        );
        links
            .iter()
            .filter(|l| l.output_node == synth_id && l.input_node == headphones_id)
            .count()
    };

    assert_eq!(count_links(&mut engine), 1);
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "linked".to_owned(),
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_REMOVE,
        serde_json::to_value(klang_protocol::RemoveRuleParams { id: rule.id }).unwrap(),
    );
    assert_eq!(count_links(&mut engine), 0);
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "plain".to_owned(),
        })
        .unwrap(),
    );

    // Load the profile with the connect rule; switching back to an empty-rule profile must
    // tear down the link instead of leaving the old rule's link behind.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "linked".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(count_links(&mut engine), 1);
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "plain".to_owned(),
        })
        .unwrap(),
    );
    let rules_plain: Vec<PatchbayRule> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(rules_plain, []);
    assert_eq!(count_links(&mut engine), 0);

    // Undo/redo of the profile switch also reconciles the link in both directions.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let rules_undo: Vec<PatchbayRule> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_PATCHBAY_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(rules_undo.len(), 1);
    assert_eq!(count_links(&mut engine), 1);

    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_REDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    assert_eq!(count_links(&mut engine), 0);
}

#[test]
fn undo_after_manual_unlink_does_not_recreate_link() {
    use klang_protocol::UnlinkParams;

    let (_dir, mut engine) = test_engine();
    let vnode: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    let comms_id = vnode.node_id.unwrap();
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let headphones_id = nodes
        .iter()
        .find(|n| n.name == "alsa_output.usb-headphones")
        .unwrap()
        .id;
    call_ok::<Vec<LinkInfo>>(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LINK,
        serde_json::to_value(LinkParams {
            output_node: comms_id,
            input_node: headphones_id,
            port_pairs: Vec::new(),
        })
        .unwrap(),
    );

    // Transaction snapshots must capture the live link both before and after the mutation.
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::MIXER_SET_GAIN,
        serde_json::to_value(SetGainParams {
            target: "comms".to_owned(),
            gain_db: Decibels::new(-3.0).unwrap(),
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_UNLINK,
        serde_json::to_value(UnlinkParams::ByNodes {
            output_node: comms_id,
            input_node: headphones_id,
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let links: Vec<LinkInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_LINKS,
        serde_json::Value::Null,
    );
    assert!(
        !links
            .iter()
            .any(|l| l.output_node == comms_id && l.input_node == headphones_id),
        "undoing a transaction that did not change links must not recreate a manually removed link"
    );
}

#[test]
fn graph_set_node_volume_marks_profile_dirty_for_autosave() {
    let (dir, mut engine) = test_engine();
    let vnode: VirtualNodeInfo = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "comms".to_owned(),
            label: "Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(klang_protocol::ProfileNameParams {
            name: "studio".to_owned(),
        })
        .unwrap(),
    );
    let node_id = vnode.node_id.unwrap();
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_SET_NODE_VOLUME,
        serde_json::to_value(SetNodeVolumeParams {
            node_id,
            gain_db: Some(Decibels::new(-5.0).unwrap()),
            mute: Some(ToggleAction::Enable),
        })
        .unwrap(),
    );
    engine.flush_autosave();
    let saved = ConfigStore::new(dir.path()).load_profile("studio").unwrap();
    let saved_node = saved
        .virtual_nodes
        .iter()
        .find(|n| n.id == "comms")
        .unwrap();
    assert!((saved_node.gain_db - (-5.0)).abs() < 1e-4);
    assert!(saved_node.muted);
}
