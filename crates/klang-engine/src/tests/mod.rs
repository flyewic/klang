//! Headless integration test suite for `KlangEngine`, split by domain.

mod config_import;
mod device_bindings;
mod device_fx;
mod history;
mod mixer_dsp;
mod profiles;
mod pw_volume_sync;
mod resume;
mod routing_graph;

use klang_config::ConfigStore;
use klang_protocol::{ClientSource, RpcOutcome, RpcRequest};
use klang_pw::MockPipeWire;

use crate::{DispatchOutcome, KlangEngine};

pub(super) fn test_engine() -> (tempfile::TempDir, KlangEngine) {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path());
    let pw = Box::new(MockPipeWire::seeded_desktop());
    (dir, KlangEngine::new(pw, store))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "convenience test helper accepting owned serde_json::Value"
)]
pub(super) fn call(
    engine: &mut KlangEngine,
    source: ClientSource,
    name: &str,
    params: serde_json::Value,
) -> DispatchOutcome {
    let req = RpcRequest::new(1_i64, name, &params).unwrap();
    engine.handle_request(source, &req)
}

pub(super) fn call_ok<T: serde::de::DeserializeOwned>(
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
