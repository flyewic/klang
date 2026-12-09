//! RPC payloads for the `services.*` namespace (dynamic capability & RPC namespace broker).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::EventTopic;

/// Default service registration lease TTL in seconds.
pub const DEFAULT_SERVICE_TTL_SECS: u32 = 30;
/// Minimum allowed service registration lease TTL in seconds.
pub const MIN_SERVICE_TTL_SECS: u32 = 5;
/// Maximum allowed service registration lease TTL in seconds.
pub const MAX_SERVICE_TTL_SECS: u32 = 300;

/// Default per-call timeout in milliseconds when `klangd` proxies an RPC to a registered service.
pub const DEFAULT_SERVICE_REQUEST_TIMEOUT_MS: u32 = 5_000;
/// Minimum allowed per-call proxy timeout in milliseconds.
pub const MIN_SERVICE_REQUEST_TIMEOUT_MS: u32 = 500;
/// Maximum allowed per-call proxy timeout in milliseconds.
pub const MAX_SERVICE_REQUEST_TIMEOUT_MS: u32 = 30_000;

/// Built-in RPC namespaces reserved by `klangd` that external services may never claim.
pub const RESERVED_SERVICE_NAMESPACES: &[&str] = &[
    "system", "graph", "virtual", "route", "mixer", "dsp", "profile", "history", "events",
    "plugins", "scripts", "services", "config", "devices",
];

/// Parameters for `services.register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterServiceParams {
    /// Service identifier slug (e.g. `"klang-control"`, `"obs-bridge"`).
    pub id: String,
    /// RPC namespace owned by this service (lowercase slug, no dots, e.g. `"midi"`).
    pub namespace: String,
    /// Capability flags advertised in `services.list` and `system.hello` (e.g. `["midi.v1"]`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Allowed method names under `<namespace>.*` (or `["*"]` to accept any method in the namespace).
    #[serde(default)]
    pub methods: Vec<String>,
    /// Event topics this service is allowed to publish via `services.publish_event`.
    #[serde(default)]
    pub topics: Vec<EventTopic>,
    /// Optional lease TTL in seconds (`5..=300`, default `30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u32>,
    /// Optional per-call proxy timeout in milliseconds (`500..=30000`, default `5000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_ms: Option<u32>,
}

/// Result returned by `services.register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisteredServiceResult {
    /// Opaque lease identifier bound to the registering socket connection.
    pub lease_id: String,
    /// Effective lease TTL in seconds.
    pub ttl_secs: u32,
    /// Effective per-call proxy timeout in milliseconds.
    pub request_timeout_ms: u32,
    /// Unix epoch timestamp in milliseconds when this lease expires unless renewed.
    pub expires_at_ms: u64,
}

/// Parameters identifying an active service lease (used by `services.heartbeat` and `services.unregister`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServiceLeaseParams {
    /// Lease identifier returned by `services.register`.
    pub lease_id: String,
}

/// Result returned by `services.heartbeat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServiceHeartbeatResult {
    /// Lease identifier that was renewed.
    pub lease_id: String,
    /// Updated Unix epoch timestamp in milliseconds when the lease expires.
    pub expires_at_ms: u64,
}

/// Public summary of a live registered service returned by `services.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServiceInfo {
    /// Service identifier slug.
    pub id: String,
    /// Claimed RPC namespace.
    pub namespace: String,
    /// Advertised capability flags.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Allowed methods in this namespace (or `["*"]`).
    #[serde(default)]
    pub methods: Vec<String>,
    /// Event topics this service may publish.
    #[serde(default)]
    pub topics: Vec<EventTopic>,
    /// Unix epoch timestamp in milliseconds when the service registered.
    pub connected_at_ms: u64,
    /// Unix epoch timestamp in milliseconds when the current lease expires.
    pub expires_at_ms: u64,
}

/// Parameters for `services.publish_event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PublishServiceEventParams {
    /// Active lease identifier proving ownership of the topic.
    pub lease_id: String,
    /// Event topic to broadcast to subscribers.
    pub topic: EventTopic,
    /// Arbitrary JSON event payload.
    #[serde(default)]
    pub payload: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_broker_wire_types_json_roundtrip() {
        let reg = RegisterServiceParams {
            id: "klang-control".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: vec!["midi.v1".to_owned()],
            methods: vec!["midi.state".to_owned()],
            topics: vec![EventTopic::Midi],
            ttl_secs: Some(30),
            request_timeout_ms: Some(5_000),
        };
        assert_eq!(
            serde_json::from_str::<RegisterServiceParams>(&serde_json::to_string(&reg).unwrap())
                .unwrap(),
            reg
        );

        let info = ServiceInfo {
            id: "klang-control".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: vec!["midi.v1".to_owned()],
            methods: vec!["*".to_owned()],
            topics: vec![EventTopic::Midi],
            connected_at_ms: 1_000,
            expires_at_ms: 31_000,
        };
        assert_eq!(
            serde_json::from_str::<ServiceInfo>(&serde_json::to_string(&info).unwrap()).unwrap(),
            info
        );

        let pub_ev = PublishServiceEventParams {
            lease_id: "lease-1".to_owned(),
            topic: EventTopic::Midi,
            payload: serde_json::json!({ "action": "input" }),
        };
        assert_eq!(
            serde_json::from_str::<PublishServiceEventParams>(
                &serde_json::to_string(&pub_ev).unwrap()
            )
            .unwrap(),
            pub_ev
        );
    }
}
