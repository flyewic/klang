//! Integration tests for the `system.restart` live state hand-over.

use std::sync::Arc;

use klang_config::{ConfigStore, DspSlotConfig, ResumeState};
use klang_dsp::PassthroughPluginHost;
use klang_protocol::{
    AcquireProfileLeaseParams, ClientSource, CreateVirtualParams, GlobalSettings, ProfileLeaseInfo,
    ProfileNameParams, UpdateGlobalSettingsParams, VirtualNodeInfo, VirtualNodeKind,
    methods::method,
};
use klang_pw::MockPipeWire;
use serde_json::json;

use super::{call_ok, test_engine};
use crate::KlangEngine;

fn restart_from(dir: &tempfile::TempDir, resume: &ResumeState) -> (KlangEngine, bool) {
    KlangEngine::with_resume_state_and_host(
        Box::new(MockPipeWire::seeded_desktop()),
        ConfigStore::new(dir.path()),
        resume,
        Arc::new(PassthroughPluginHost),
    )
}

fn create_sink(engine: &mut KlangEngine, id: &str) {
    call_ok::<serde_json::Value>(
        engine,
        ClientSource::Cli,
        method::VIRTUAL_CREATE,
        json!(CreateVirtualParams {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
            color: None,
            dsp: Vec::new(),
        }),
    );
}

fn save_profile(engine: &mut KlangEngine, name: &str) {
    call_ok::<serde_json::Value>(
        engine,
        ClientSource::Cli,
        method::PROFILE_SAVE,
        json!(ProfileNameParams {
            name: name.to_owned()
        }),
    );
}

fn virtual_ids(engine: &mut KlangEngine) -> Vec<String> {
    let list: Vec<VirtualNodeInfo> = call_ok(
        engine,
        ClientSource::Cli,
        method::VIRTUAL_LIST,
        serde_json::Value::Null,
    );
    list.into_iter().map(|v| v.id).collect()
}

#[test]
fn unsaved_edits_survive_restart_without_touching_the_saved_profile() {
    let (dir, mut engine) = test_engine();
    let _cfg: GlobalSettings = call_ok(
        &mut engine,
        ClientSource::Cli,
        method::CONFIG_UPDATE,
        json!(UpdateGlobalSettingsParams {
            auto_save: Some(false),
            ..Default::default()
        }),
    );
    create_sink(&mut engine, "music");
    save_profile(&mut engine, "studio");
    create_sink(&mut engine, "unsaved");

    let resume = engine.export_resume_state().unwrap();
    assert_eq!(resume.active_profile.as_deref(), Some("studio"));
    engine.shutdown();
    drop(engine);

    let (mut next, restored) = restart_from(&dir, &resume);
    assert!(restored);
    assert_eq!(next.active_profile(), Some("studio"));
    assert_eq!(virtual_ids(&mut next), ["music", "unsaved"]);

    let saved = ConfigStore::new(dir.path()).load_profile("studio").unwrap();
    let saved_ids: Vec<&str> = saved.virtual_nodes.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(saved_ids, ["music"], "restart must not save unsaved edits");
}

#[test]
fn active_lease_hands_over_the_base_profile() {
    let (dir, mut engine) = test_engine();
    save_profile(&mut engine, "base");
    create_sink(&mut engine, "game");
    save_profile(&mut engine, "gaming");
    call_ok::<serde_json::Value>(
        &mut engine,
        ClientSource::Cli,
        method::PROFILE_LOAD,
        json!(ProfileNameParams {
            name: "base".to_owned()
        }),
    );
    let lease: ProfileLeaseInfo = call_ok(
        &mut engine,
        ClientSource::Control,
        method::PROFILE_LEASES_ACQUIRE,
        json!(AcquireProfileLeaseParams {
            profile: "gaming".to_owned(),
            owner: "gamemode".to_owned(),
            priority: 50,
            ttl_secs: Some(30),
        }),
    );
    assert!(lease.active);
    assert_eq!(engine.active_profile(), Some("gaming"));

    let resume = engine.export_resume_state().unwrap();
    assert_eq!(resume.active_profile.as_deref(), Some("base"));
    assert_eq!(resume.profile.virtual_nodes, Vec::new());
    engine.shutdown();
    drop(engine);

    let (mut next, restored) = restart_from(&dir, &resume);
    assert!(restored);
    assert_eq!(next.active_profile(), Some("base"));
    assert_eq!(virtual_ids(&mut next), Vec::<String>::new());
}

#[test]
fn unusable_hand_over_falls_back_to_the_default_profile() {
    let (dir, mut engine) = test_engine();
    create_sink(&mut engine, "music");
    save_profile(&mut engine, "default");
    let mut resume = engine.export_resume_state().unwrap();
    engine.shutdown();
    drop(engine);

    resume.active_profile = Some("broken".to_owned());
    if let Some(node) = resume.profile.virtual_nodes.first_mut() {
        node.dsp_chain.push(DspSlotConfig {
            slot_id: "x".to_owned(),
            effect: "no_such_effect".to_owned(),
            bypassed: false,
            params: toml::Table::new(),
        });
    }

    let (mut next, restored) = restart_from(&dir, &resume);
    assert!(!restored);
    assert_eq!(next.active_profile(), Some("default"));
    assert_eq!(virtual_ids(&mut next), ["music"]);
}
