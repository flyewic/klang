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
    use klang_config::ConfigStore;
    use klang_protocol::{
        BatchOperation, BatchParams, ClientSource, CreateVirtualParams, Decibels,
        ProfileNameParams, Revision, RpcErrorCode, RpcOutcome, RpcRequest, SetGainParams,
        ToggleAction, ToggleTargetParams, UndoRedoParams, VirtualNodeKind, methods::method,
    };
    use klang_pw::MockPipeWire;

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
            ClientSource::Mcp,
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

        // Valid mute via MCP, then undo via GUI.
        let muted = call(
            &mut engine,
            ClientSource::Mcp,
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
            ClientSource::Mcp,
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
            ClientSource::Mcp,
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
}
