//! Integration tests for profile save/load/delete reconciliation and gain safety policies.

use crate::KlangEngine;
use klang_config::{
    ConfigStore, ProfileConfig, RoutingRuleConfig, RuleMatchFieldConfig, VirtualNodeConfig,
    VirtualNodeKindConfig,
};
use klang_protocol::{
    AddEffectParams, AddRuleParams, AudioStatus, ClientSource, CreateVirtualParams, Decibels,
    DspEffectParams, DspSlot, EqBand, EqFilterKind, NodeInfo, ProfileNameParams, ProfileSummary,
    RoutingRule, RpcErrorCode, RpcOutcome, RuleMatchField, TargetNodeParams, UndoRedoParams,
    VirtualNodeKind, methods::method,
};
use klang_pw::MockPipeWire;

use super::{call, call_ok, test_engine};

#[test]
fn profile_save_and_load_reconciles_state() {
    let (_dir, mut engine) = test_engine();

    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "media".to_owned(),
            label: "Media".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    let saved = call(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "studio".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(saved.response.outcome, RpcOutcome::Result(_)));

    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_DELETE,
        serde_json::json!({ "id": "media" }),
    );
    let loaded = call(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "studio".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(loaded.response.outcome, RpcOutcome::Result(_)));

    let list = call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        serde_json::Value::Null,
    );
    let RpcOutcome::Result(val) = list.response.outcome else {
        panic!("expected list result");
    };
    assert_eq!(val.as_array().unwrap().len(), 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end profile DSP roundtrip and ID collision test"
)]
fn profile_roundtrip_preserves_dsp_chains_and_avoids_id_collisions() {
    let (dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "mic".to_owned(),
            label: "Mic".to_owned(),
            kind: VirtualNodeKind::Source,
            channels: 1,
            color: None,
            dsp: Vec::new(),
        })
        .unwrap(),
    );

    let eq = DspEffectParams::ParametricEq {
        preamp_db: Decibels::new(-2.0).unwrap(),
        bands: vec![EqBand {
            enabled: true,
            kind: EqFilterKind::HighPass,
            freq_hz: 80.0,
            gain_db: Decibels::ZERO,
            q: 0.707,
            channel: klang_protocol::EqChannel::Both,
        }],
    };
    call(
        &mut engine,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "mic".to_owned(),
            effect: eq.clone(),
            index: None,
        })
        .unwrap(),
    );
    call(
        &mut engine,
        ClientSource::Cli,
        method::ROUTE_RULES_ADD,
        serde_json::to_value(AddRuleParams {
            match_field: RuleMatchField::Binary,
            pattern: "obs*".to_owned(),
            target: "mic".to_owned(),
        })
        .unwrap(),
    );
    call(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "podcast".to_owned(),
        })
        .unwrap(),
    );

    let store = ConfigStore::new(dir.path());
    let mut engine2 = KlangEngine::new(Box::new(MockPipeWire::seeded_desktop()), store);
    let loaded = call(
        &mut engine2,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "podcast".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(loaded.response.outcome, RpcOutcome::Result(_)));

    let chain: Vec<DspSlot> = call_ok(
        &mut engine2,
        ClientSource::Cli,
        method::DSP_GET_CHAIN,
        serde_json::to_value(TargetNodeParams {
            target: "mic".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].slot_id, "slot-1");
    assert_eq!(chain[0].effect, eq);

    let new_rule: RoutingRule = call_ok(
        &mut engine2,
        ClientSource::Cli,
        method::ROUTE_RULES_ADD,
        serde_json::to_value(AddRuleParams {
            match_field: RuleMatchField::Binary,
            pattern: "firefox*".to_owned(),
            target: "mic".to_owned(),
        })
        .unwrap(),
    );
    assert_ne!(new_rule.id, "rule-1");

    let new_slot: DspSlot = call_ok(
        &mut engine2,
        ClientSource::Cli,
        method::DSP_ADD_EFFECT,
        serde_json::to_value(AddEffectParams {
            target: "mic".to_owned(),
            effect: DspEffectParams::Limiter {
                ceiling_db: Decibels::new(-1.0).unwrap(),
                release_ms: 50.0,
            },
            index: None,
        })
        .unwrap(),
    );
    assert_ne!(new_slot.slot_id, "slot-1");

    let resaved = call(
        &mut engine2,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "podcast".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(resaved.response.outcome, RpcOutcome::Result(_)));
}

#[test]
fn profile_delete_is_undoable_and_unrelated_undo_preserves_saved_active_profile() {
    let (_dir, mut engine) = test_engine();
    call(
        &mut engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        serde_json::to_value(CreateVirtualParams {
            id: "music".to_owned(),
            label: "Music".to_owned(),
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
        method::PROFILE_SAVE,
        serde_json::to_value(ProfileNameParams {
            name: "studio".to_owned(),
        })
        .unwrap(),
    );

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let status: AudioStatus = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::SYSTEM_STATUS,
        serde_json::Value::Null,
    );
    assert_eq!(status.active_profile.as_deref(), Some("studio"));

    let del = call(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_DELETE,
        serde_json::to_value(ProfileNameParams {
            name: "studio".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(del.response.outcome, RpcOutcome::Result(_)));
    let list_deleted: Vec<ProfileSummary> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(list_deleted, Vec::<ProfileSummary>::new());

    call(
        &mut engine,
        ClientSource::Cli,
        method::HISTORY_UNDO,
        serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
    );
    let list_restored: Vec<ProfileSummary> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(list_restored.len(), 1);
    assert_eq!(list_restored[0].name, "studio");
    assert!(list_restored[0].active);
}

#[test]
fn profile_load_rejects_gain_above_ceiling_and_startup_clamps() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let dangerous = ProfileConfig {
        virtual_nodes: vec![VirtualNodeConfig {
            id: "loud".to_owned(),
            label: "Loud".to_owned(),
            kind: VirtualNodeKindConfig::Sink,
            channels: 2,
            color: None,
            gain_db: 24.0,
            pan: 0.0,
            muted: false,
            solo: false,
            mono: false,
            sends: std::collections::BTreeMap::new(),
            dsp_chain: Vec::new(),
        }],
        rules: vec![RoutingRuleConfig {
            id: "rule-1".to_owned(),
            match_field: RuleMatchFieldConfig::Binary,
            pattern: "firefox".to_owned(),
            target: "loud".to_owned(),
        }],
        patchbay_rules: Vec::new(),
        device_fx: Vec::new(),
    };
    store.save_profile("too_loud", &dangerous).unwrap();
    store.save_profile("default", &dangerous).unwrap();

    let mut engine = KlangEngine::new(
        Box::new(MockPipeWire::seeded_desktop()),
        ConfigStore::new(dir.path()),
    );
    let nodes: Vec<NodeInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::GRAPH_LIST_NODES,
        serde_json::Value::Null,
    );
    let loud = nodes.iter().find(|n| n.name == "klang.sink.loud").unwrap();
    assert!(loud.gain_db.get() <= 12.0);

    let res = call(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "too_loud".to_owned(),
        })
        .unwrap(),
    );
    assert!(matches!(
        res.response.outcome,
        RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end profile lease priority, heartbeat, release, and manual-load clear test"
)]
fn profile_leases_arbitrate_priority_restore_base_and_clear_on_manual_load() {
    use klang_protocol::{AcquireProfileLeaseParams, ProfileLeaseInfo, ProfileLeaseTokenParams};

    let (_dir, mut engine) = test_engine();
    for name in ["base", "music", "gaming"] {
        call_ok::<serde_json::Value>(
            &mut engine,
            ClientSource::Cli,
            method::PROFILE_SAVE,
            serde_json::to_value(ProfileNameParams {
                name: name.to_owned(),
            })
            .unwrap(),
        );
    }
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "base".to_owned(),
        })
        .unwrap(),
    );
    assert_eq!(engine.active_profile(), Some("base"));

    // Acquire low-priority lease ("music", priority 10).
    let music_lease: ProfileLeaseInfo = call_ok(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_ACQUIRE,
        serde_json::to_value(AcquireProfileLeaseParams {
            profile: "music".to_owned(),
            owner: "mpris".to_owned(),
            priority: 10,
            ttl_secs: Some(30),
        })
        .unwrap(),
    );
    assert!(music_lease.active);
    assert_eq!(engine.active_profile(), Some("music"));

    // Acquire higher-priority lease ("gaming", priority 50) -> overrides "music".
    let gaming_lease: ProfileLeaseInfo = call_ok(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_ACQUIRE,
        serde_json::to_value(AcquireProfileLeaseParams {
            profile: "gaming".to_owned(),
            owner: "gamemode".to_owned(),
            priority: 50,
            ttl_secs: Some(30),
        })
        .unwrap(),
    );
    assert!(gaming_lease.active);
    assert_eq!(engine.active_profile(), Some("gaming"));

    // Heartbeat renews the gaming lease.
    let renewed: ProfileLeaseInfo = call_ok(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_HEARTBEAT,
        serde_json::to_value(ProfileLeaseTokenParams {
            token: gaming_lease.token.clone(),
            ttl_secs: Some(60),
        })
        .unwrap(),
    );
    assert_eq!(renewed.ttl_secs, 60);
    assert!(renewed.active);

    // Releasing gaming reverts to the next active lease ("music").
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_RELEASE,
        serde_json::to_value(ProfileLeaseTokenParams {
            token: gaming_lease.token,
            ttl_secs: None,
        })
        .unwrap(),
    );
    assert_eq!(engine.active_profile(), Some("music"));

    // Releasing music restores the user's base profile ("base").
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_RELEASE,
        serde_json::to_value(ProfileLeaseTokenParams {
            token: music_lease.token,
            ttl_secs: None,
        })
        .unwrap(),
    );
    assert_eq!(engine.active_profile(), Some("base"));

    // Manual profile.load clears any active leases.
    let _held: ProfileLeaseInfo = call_ok(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_ACQUIRE,
        serde_json::to_value(AcquireProfileLeaseParams {
            profile: "gaming".to_owned(),
            owner: "gamemode".to_owned(),
            priority: 50,
            ttl_secs: Some(30),
        })
        .unwrap(),
    );
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        serde_json::to_value(ProfileNameParams {
            name: "music".to_owned(),
        })
        .unwrap(),
    );
    let remaining: Vec<ProfileLeaseInfo> = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LEASES_LIST,
        serde_json::Value::Null,
    );
    assert_eq!(remaining, []);
    assert_eq!(engine.active_profile(), Some("music"));
}
