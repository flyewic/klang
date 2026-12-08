//! Headless daemon engine composing PipeWire, inline DSP, configuration, protocol, and unified undo/redo.

mod engine;
mod state;

pub use engine::{DispatchOutcome, KlangEngine};
pub use state::EngineState;

/// Returns a summary of the core subsystem identifiers wired into `klang-engine`.
pub fn engine_banner() -> (&'static str, &'static str, &'static str, u32, usize) {
    let effects = klang_effects::EffectRegistry::with_builtins()
        .descriptors()
        .len();
    (
        klang_protocol::PROTOCOL_VERSION,
        klang_config::CONFIG_DIR_NAME,
        klang_pw::MANAGED_PROPERTY,
        klang_dsp::DEFAULT_SAMPLE_RATE_HZ,
        effects,
    )
}

#[cfg(test)]
mod tests {
    use klang_config::{
        ConfigStore, ProfileConfig, RoutingRuleConfig, RuleMatchFieldConfig, VirtualNodeConfig,
        VirtualNodeKindConfig,
    };
    use klang_protocol::{
        AddEffectParams, AddRuleParams, AppStreamInfo, AssignAppParams, AudioStatus,
        BatchOperation, BatchParams, ClientSource, CreateVirtualParams, Decibels, DspEffectParams,
        DspSlot, EqBand, EqFilterKind, EventTopic, HistoryEntry, LinkParams, NodeId, NodeInfo,
        PortId, PortPair, ProfileNameParams, ProfileSummary, ReorderEffectsParams, Revision,
        RoutingRule, RpcErrorCode, RpcOutcome, RpcRequest, RuleMatchField, SetGainParams,
        TargetNodeParams, ToggleAction, ToggleTargetParams, UndoRedoParams, VirtualNodeKind,
        methods::method,
    };
    use klang_pw::{MediaClass, MockPipeWire, PipeWireBackend as _};

    use super::*;

    fn test_engine() -> (tempfile::TempDir, KlangEngine) {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let pw = Box::new(MockPipeWire::seeded_desktop());
        (dir, KlangEngine::new(pw, store))
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "convenience test helper accepting owned serde_json::Value"
    )]
    fn call(
        engine: &mut KlangEngine,
        source: ClientSource,
        name: &str,
        params: serde_json::Value,
    ) -> DispatchOutcome {
        let req = RpcRequest::new(1_i64, name, &params).unwrap();
        engine.handle_request(source, &req)
    }

    #[test]
    fn virtual_node_gain_safety_ceiling_and_unified_undo_redo() {
        let (_dir, mut engine) = test_engine();

        // Create virtual sink.
        let out = call(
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
        assert!(matches!(out.response.outcome, RpcOutcome::Result(_)));
        assert_eq!(engine.revision(), Revision(1));

        // Safety ceiling rejects +15 dB (> default +12 dB).
        let unsafe_gain = call(
            &mut engine,
            ClientSource::Agent,
            method::MIXER_SET_GAIN,
            serde_json::to_value(SetGainParams {
                target: "comms".to_owned(),
                gain_db: Decibels::new(15.0).unwrap(),
            })
            .unwrap(),
        );
        assert!(matches!(
            unsafe_gain.response.outcome,
            RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
        ));

        // Valid mute via agent, then undo via GUI.
        let muted = call(
            &mut engine,
            ClientSource::Agent,
            method::MIXER_SET_MUTE,
            serde_json::to_value(ToggleTargetParams {
                target: "comms".to_owned(),
                action: ToggleAction::Enable,
            })
            .unwrap(),
        );
        assert!(matches!(muted.response.outcome, RpcOutcome::Result(_)));

        let undone = call(
            &mut engine,
            ClientSource::Gui,
            method::HISTORY_UNDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        assert!(matches!(undone.response.outcome, RpcOutcome::Result(_)));

        // Redo re-applies the mute.
        let redone = call(
            &mut engine,
            ClientSource::Cli,
            method::HISTORY_REDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        assert!(matches!(redone.response.outcome, RpcOutcome::Result(_)));
    }

    #[test]
    fn batch_enforces_revision_and_rolls_back_on_error() {
        let (_dir, mut engine) = test_engine();

        // Wrong expected_revision fails with REVISION_CONFLICT.
        let conflict = call(
            &mut engine,
            ClientSource::Agent,
            method::HISTORY_BATCH,
            serde_json::to_value(BatchParams {
                label: "bad rev".to_owned(),
                expected_revision: Some(Revision(99)),
                operations: Vec::new(),
            })
            .unwrap(),
        );
        assert!(matches!(
            conflict.response.outcome,
            RpcOutcome::Error(err) if err.code == RpcErrorCode::REVISION_CONFLICT
        ));

        // Batch where op #2 fails must roll back op #1 (virtual node creation).
        let current_rev = engine.revision();
        let failed = call(
            &mut engine,
            ClientSource::Agent,
            method::HISTORY_BATCH,
            serde_json::to_value(BatchParams {
                label: "atomic rollback".to_owned(),
                expected_revision: Some(current_rev),
                operations: vec![
                    BatchOperation {
                        method: method::VIRTUAL_CREATE.to_owned(),
                        params: serde_json::to_value(CreateVirtualParams {
                            id: "temp".to_owned(),
                            label: "Temp".to_owned(),
                            kind: VirtualNodeKind::Sink,
                            channels: 2,
                            color: None,
                            dsp: Vec::new(),
                        })
                        .unwrap(),
                    },
                    BatchOperation {
                        method: method::MIXER_SET_GAIN.to_owned(),
                        params: serde_json::to_value(SetGainParams {
                            target: "temp".to_owned(),
                            gain_db: Decibels::new(99.0).unwrap(),
                        })
                        .unwrap(),
                    },
                ],
            })
            .unwrap(),
        );
        assert!(matches!(
            failed.response.outcome,
            RpcOutcome::Error(err) if err.code == RpcErrorCode::SAFETY_LIMIT
        ));

        // "temp" must not exist after rollback.
        let list = call(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_LIST,
            serde_json::Value::Null,
        );
        let RpcOutcome::Result(val) = list.response.outcome else {
            panic!("expected list result");
        };
        assert_eq!(val.as_array().unwrap().len(), 0);
    }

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

        // Delete "media", then reload "studio" -> "media" comes back.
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

    fn call_ok<T: serde::de::DeserializeOwned>(
        engine: &mut KlangEngine,
        source: ClientSource,
        name: &str,
        params: serde_json::Value,
    ) -> T {
        let out = call(engine, source, name, params);
        let RpcOutcome::Result(val) = out.response.outcome else {
            panic!("expected ok result for {name}");
        };
        serde_json::from_value(val).unwrap()
    }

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

        // Route Discord to hardware speakers by PipeWire numeric node ID string.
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

        // Undo must restore Discord back to default headphones.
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

        // Failed atomic batch that routes Discord then fails must restore Discord's route.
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

        // Discord must now be routed to the virtual sink "comms".
        let RpcOutcome::Result(apps_val) = call(
            &mut engine,
            ClientSource::Cli,
            method::ROUTE_LIST_APPS,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected apps");
        };
        let apps: Vec<AppStreamInfo> = serde_json::from_value(apps_val).unwrap();
        let discord = apps
            .iter()
            .find(|a| a.binary.as_deref() == Some("Discord"))
            .unwrap();
        assert_eq!(discord.target_virtual_id.as_deref(), Some("comms"));

        // Undo removes the rule and restores Discord to default sink.
        call(
            &mut engine,
            ClientSource::Cli,
            method::HISTORY_UNDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        let RpcOutcome::Result(apps_after) = call(
            &mut engine,
            ClientSource::Cli,
            method::ROUTE_LIST_APPS,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected apps");
        };
        let apps_after: Vec<AppStreamInfo> = serde_json::from_value(apps_after).unwrap();
        let discord_after = apps_after
            .iter()
            .find(|a| a.binary.as_deref() == Some("Discord"))
            .unwrap();
        assert_eq!(discord_after.target_virtual_id, None);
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

        // Boot a fresh engine against the same config store and load "podcast".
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

        // Adding another rule and DSP slot must not collide with loaded "rule-1" / "slot-1".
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

        // Re-saving must pass ProfileConfig::validate() cleanly (no duplicate IDs).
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

        // Unrelated undo (undoing virtual.create) must not erase active_profile "studio".
        call(
            &mut engine,
            ClientSource::Cli,
            method::HISTORY_UNDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        let RpcOutcome::Result(status_val) = call(
            &mut engine,
            ClientSource::Cli,
            method::SYSTEM_STATUS,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected status");
        };
        let status: AudioStatus = serde_json::from_value(status_val).unwrap();
        assert_eq!(status.active_profile.as_deref(), Some("studio"));

        // Deleting "studio" is undoable and restores both disk file and active_profile.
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
        let RpcOutcome::Result(list_deleted) = call(
            &mut engine,
            ClientSource::Cli,
            method::PROFILE_LIST,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected profile list");
        };
        let list_deleted: Vec<ProfileSummary> = serde_json::from_value(list_deleted).unwrap();
        assert_eq!(list_deleted, Vec::<ProfileSummary>::new());

        call(
            &mut engine,
            ClientSource::Cli,
            method::HISTORY_UNDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        let RpcOutcome::Result(list_restored) = call(
            &mut engine,
            ClientSource::Cli,
            method::PROFILE_LIST,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected profile list");
        };
        let list_restored: Vec<ProfileSummary> = serde_json::from_value(list_restored).unwrap();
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
        };
        store.save_profile("too_loud", &dangerous).unwrap();
        store.save_profile("default", &dangerous).unwrap();

        // Startup clamps default profile gain to the configured ceiling (+12.0 dB).
        let mut engine = KlangEngine::new(
            Box::new(MockPipeWire::seeded_desktop()),
            ConfigStore::new(dir.path()),
        );
        let RpcOutcome::Result(nodes_val) = call(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_LIST_NODES,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected nodes");
        };
        let nodes: Vec<NodeInfo> = serde_json::from_value(nodes_val).unwrap();
        let loud = nodes.iter().find(|n| n.name == "klang.sink.loud").unwrap();
        assert!(loud.gain_db.get() <= 12.0);

        // Explicit profile.load rejects gains above the safety ceiling with SAFETY_LIMIT.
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
    fn mixer_set_gain_and_mute_support_hardware_nodes_with_undo() {
        let (_dir, mut engine) = test_engine();
        let RpcOutcome::Result(nodes_val) = call(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_LIST_NODES,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected nodes");
        };
        let nodes: Vec<NodeInfo> = serde_json::from_value(nodes_val).unwrap();
        let headphones_id = nodes
            .iter()
            .find(|n| n.name == "alsa_output.usb-headphones")
            .unwrap()
            .id;

        let gained = call(
            &mut engine,
            ClientSource::Cli,
            method::MIXER_SET_GAIN,
            serde_json::to_value(SetGainParams {
                target: headphones_id.to_string(),
                gain_db: Decibels::new(-6.0).unwrap(),
            })
            .unwrap(),
        );
        assert!(matches!(gained.response.outcome, RpcOutcome::Result(_)));

        let muted = call(
            &mut engine,
            ClientSource::Cli,
            method::MIXER_SET_MUTE,
            serde_json::to_value(ToggleTargetParams {
                target: headphones_id.to_string(),
                action: ToggleAction::Enable,
            })
            .unwrap(),
        );
        assert!(matches!(muted.response.outcome, RpcOutcome::Result(_)));

        let RpcOutcome::Result(nodes_after) = call(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_LIST_NODES,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected nodes");
        };
        let nodes_after: Vec<NodeInfo> = serde_json::from_value(nodes_after).unwrap();
        let hp = nodes_after.iter().find(|n| n.id == headphones_id).unwrap();
        assert!((hp.gain_db.get() - (-6.0)).abs() < 1e-4);
        assert!(hp.muted);

        // Undo both mute and gain.
        call(
            &mut engine,
            ClientSource::Cli,
            method::HISTORY_UNDO,
            serde_json::to_value(UndoRedoParams { count: 2 }).unwrap(),
        );
        let RpcOutcome::Result(nodes_undone) = call(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_LIST_NODES,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected nodes");
        };
        let nodes_undone: Vec<NodeInfo> = serde_json::from_value(nodes_undone).unwrap();
        let hp_undone = nodes_undone.iter().find(|n| n.id == headphones_id).unwrap();
        assert!((hp_undone.gain_db.get() - 0.0).abs() < 1e-4);
        assert!(!hp_undone.muted);
    }

    #[test]
    fn batch_undo_and_redo_emit_affected_topic_events_and_history_list_keeps_redo() {
        let (_dir, mut engine) = test_engine();
        let batch_out = call(
            &mut engine,
            ClientSource::Agent,
            method::HISTORY_BATCH,
            serde_json::to_value(BatchParams {
                label: "setup comms".to_owned(),
                expected_revision: None,
                operations: vec![
                    BatchOperation {
                        method: method::VIRTUAL_CREATE.to_owned(),
                        params: serde_json::to_value(CreateVirtualParams {
                            id: "comms".to_owned(),
                            label: "Comms".to_owned(),
                            kind: VirtualNodeKind::Sink,
                            channels: 2,
                            color: None,
                            dsp: Vec::new(),
                        })
                        .unwrap(),
                    },
                    BatchOperation {
                        method: method::MIXER_SET_MUTE.to_owned(),
                        params: serde_json::to_value(ToggleTargetParams {
                            target: "comms".to_owned(),
                            action: ToggleAction::Enable,
                        })
                        .unwrap(),
                    },
                ],
            })
            .unwrap(),
        );
        assert!(matches!(batch_out.response.outcome, RpcOutcome::Result(_)));
        let batch_topics: Vec<EventTopic> = batch_out.events.iter().map(|e| e.topic).collect();
        assert!(batch_topics.contains(&EventTopic::Virtual));
        assert!(batch_topics.contains(&EventTopic::Mixer));
        assert!(batch_topics.contains(&EventTopic::History));

        let undo_out = call(
            &mut engine,
            ClientSource::Gui,
            method::HISTORY_UNDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        let undo_topics: Vec<EventTopic> = undo_out.events.iter().map(|e| e.topic).collect();
        assert!(undo_topics.contains(&EventTopic::Virtual));
        assert!(undo_topics.contains(&EventTopic::History));

        // history.list must still include the undone transaction while it is redoable.
        let RpcOutcome::Result(hist_val) = call(
            &mut engine,
            ClientSource::Gui,
            method::HISTORY_LIST,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected history list");
        };
        let entries: Vec<HistoryEntry> = serde_json::from_value(hist_val).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "setup comms");

        let redo_out = call(
            &mut engine,
            ClientSource::Gui,
            method::HISTORY_REDO,
            serde_json::to_value(UndoRedoParams { count: 1 }).unwrap(),
        );
        let redo_topics: Vec<EventTopic> = redo_out.events.iter().map(|e| e.topic).collect();
        assert!(redo_topics.contains(&EventTopic::Virtual));
        assert!(redo_topics.contains(&EventTopic::Mixer));
        assert!(redo_topics.contains(&EventTopic::History));
    }

    #[test]
    fn capture_stream_reports_linked_source_and_explicit_port_pairs_are_rejected() {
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
        let RpcOutcome::Result(apps_val) = call(
            &mut engine,
            ClientSource::Cli,
            method::ROUTE_LIST_APPS,
            serde_json::Value::Null,
        )
        .response
        .outcome
        else {
            panic!("expected apps");
        };
        let apps: Vec<AppStreamInfo> = serde_json::from_value(apps_val).unwrap();
        let obs = apps
            .iter()
            .find(|a| a.node_id == NodeId(obs_capture.0))
            .unwrap();
        assert_eq!(obs.target_node_id, Some(NodeId(mic_id.0)));

        // Non-empty port_pairs must be rejected rather than silently ignored.
        let link_res = call(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_LINK,
            serde_json::to_value(LinkParams {
                output_node: NodeId(mic_id.0),
                input_node: NodeId(obs_capture.0),
                port_pairs: vec![PortPair {
                    output_port: PortId(1),
                    input_port: PortId(2),
                }],
            })
            .unwrap(),
        );
        assert!(matches!(
            link_res.response.outcome,
            RpcOutcome::Error(err) if err.code == RpcErrorCode::INVALID_PARAMS
        ));
    }

    #[test]
    fn failed_dsp_reorder_does_not_corrupt_chain_state() {
        let (_dir, mut engine) = test_engine();
        call(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_CREATE,
            serde_json::to_value(CreateVirtualParams {
                id: "vocals".to_owned(),
                label: "Vocals".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: None,
                dsp: vec![
                    DspEffectParams::Limiter {
                        ceiling_db: Decibels::new(-1.0).unwrap(),
                        release_ms: 40.0,
                    },
                    DspEffectParams::NoiseSuppression {
                        vad_threshold: 0.5,
                        mix: 1.0,
                    },
                ],
            })
            .unwrap(),
        );

        let bad = call(
            &mut engine,
            ClientSource::Cli,
            method::DSP_REORDER,
            serde_json::to_value(ReorderEffectsParams {
                target: "vocals".to_owned(),
                slot_ids: vec!["slot-1".to_owned(), "slot-1".to_owned()],
            })
            .unwrap(),
        );
        assert!(matches!(bad.response.outcome, RpcOutcome::Error(_)));

        // Chain must still contain both slots intact.
        let RpcOutcome::Result(chain_val) = call(
            &mut engine,
            ClientSource::Cli,
            method::DSP_GET_CHAIN,
            serde_json::to_value(TargetNodeParams {
                target: "vocals".to_owned(),
            })
            .unwrap(),
        )
        .response
        .outcome
        else {
            panic!("expected chain");
        };
        let chain: Vec<DspSlot> = serde_json::from_value(chain_val).unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].slot_id, "slot-1");
        assert_eq!(chain[1].slot_id, "slot-2");
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "covers channel count, graph volume sync, rule update, link restore, and node spec change"
    )]
    fn graph_volume_sync_remember_update_link_restore_and_channel_count() {
        let (_dir, mut engine) = test_engine();

        // Mono mic must report channels == 1 rather than hardcoded 2.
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

        // Create virtual sink, link to headphones, then delete and undo -> link must be restored.
        let vnode: klang_protocol::VirtualNodeInfo = call_ok(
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

        // graph.set_node_volume on a virtual node must sync VirtualNodeInfo and emit Mixer event.
        let vol_out = call(
            &mut engine,
            ClientSource::Cli,
            method::GRAPH_SET_NODE_VOLUME,
            serde_json::to_value(klang_protocol::SetNodeVolumeParams {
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
        let vlist: Vec<klang_protocol::VirtualNodeInfo> = call_ok(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_LIST,
            serde_json::Value::Null,
        );
        assert!((vlist[0].gain_db.get() - (-3.0)).abs() < 1e-4);
        assert!(vlist[0].muted);

        // Delete virtual node, then undo -> recreated node must be linked to headphones again.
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
        let vlist_after: Vec<klang_protocol::VirtualNodeInfo> = call_ok(
            &mut engine,
            ClientSource::Cli,
            method::VIRTUAL_LIST,
            serde_json::Value::Null,
        );
        let recreated_id = vlist_after[0].node_id.unwrap();
        let links: Vec<klang_protocol::LinkInfo> = call_ok(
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

        // Remembered reassignment must update an existing rule's target.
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
}
