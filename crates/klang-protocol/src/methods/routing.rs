//! RPC payloads for the `route.*` namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{NodeId, RuleMatchField};

/// Active application audio stream discovered in PipeWire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppStreamInfo {
    /// Live PipeWire stream node ID.
    pub node_id: NodeId,
    /// Application display name (`application.name`).
    pub app_name: String,
    /// Executable binary name (`application.process.binary`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// PipeWire `media.role`, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_role: Option<String>,
    /// Current target sink/source node ID, if linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<NodeId>,
    /// Current target Klang virtual node logical ID, if routed to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_virtual_id: Option<String>,
}

/// Parameters for `route.assign_app`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AssignAppParams {
    /// Application stream node ID.
    pub app_node_id: NodeId,
    /// Target sink/source node ID or Klang virtual node logical ID.
    pub target: String,
    /// When `true`, also save a persistent auto-routing rule for this app.
    #[serde(default)]
    pub remember: bool,
}

/// Persistent app auto-routing rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoutingRule {
    /// Unique rule identifier.
    pub id: String,
    /// Stream metadata field to match against.
    pub match_field: RuleMatchField,
    /// Case-insensitive glob or exact pattern.
    pub pattern: String,
    /// Target virtual or hardware node identifier.
    pub target: String,
}

/// Parameters for `route.rules.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddRuleParams {
    /// Stream metadata field to match against.
    pub match_field: RuleMatchField,
    /// Case-insensitive glob or exact pattern.
    pub pattern: String,
    /// Target virtual or hardware node identifier.
    pub target: String,
}

/// Parameters for `route.rules.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveRuleParams {
    /// Rule identifier to remove.
    pub id: String,
}
