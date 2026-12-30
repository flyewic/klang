//! RPC payloads for the `route.*` namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{NodeId, RuleMatchField};

/// Signal direction of an application audio stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamDirection {
    /// Application playback stream (`Stream/Output/Audio`).
    #[default]
    StreamOut,
    /// Application capture stream (`Stream/Input/Audio`).
    StreamIn,
}

/// Active application audio stream discovered in PipeWire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AppStreamInfo {
    /// Live PipeWire stream node ID.
    pub node_id: NodeId,
    /// Application display name (`application.name`).
    pub app_name: String,
    /// Stream direction (`stream_out` playback or `stream_in` capture).
    #[serde(default)]
    pub direction: StreamDirection,
    /// Per-stream media title (`media.name`, e.g. browser tab or game stream name), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_name: Option<String>,
    /// Executable binary name (`application.process.binary`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// PipeWire `media.role`, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_role: Option<String>,
    /// Current stream gain in dB.
    #[serde(default)]
    pub gain_db: f32,
    /// Current stream mute flag.
    #[serde(default)]
    pub muted: bool,
    /// OS process ID (`application.process.id`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Desktop icon name (`application.icon-name`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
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
    /// Whether to also save or update a persistent auto-routing rule for this app.
    /// When omitted, falls back to `global.remember_app_routes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<bool>,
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

/// Action performed by a persistent port-to-port patchbay connection rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PatchbayRuleAction {
    /// Ensure matching output and input ports/nodes remain linked.
    #[default]
    Connect,
    /// Ensure matching links are disconnected whenever discovered.
    Block,
}

const fn default_true() -> bool {
    true
}

/// Persistent port-to-port patchbay connection rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchbayRule {
    /// Unique rule identifier.
    pub id: String,
    /// Case-insensitive glob matching PipeWire `node.name` or Klang virtual node ID.
    pub output_node: String,
    /// Optional case-insensitive glob matching output port name or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_port: Option<String>,
    /// Case-insensitive glob matching PipeWire `node.name` or Klang virtual node ID.
    pub input_node: String,
    /// Optional case-insensitive glob matching input port name or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_port: Option<String>,
    /// Whether to maintain or block matching links.
    #[serde(default)]
    pub action: PatchbayRuleAction,
    /// Whether this rule is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Parameters for `route.patchbay.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddPatchbayRuleParams {
    /// Case-insensitive glob matching PipeWire `node.name` or Klang virtual node ID.
    pub output_node: String,
    /// Optional case-insensitive glob matching output port name or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_port: Option<String>,
    /// Case-insensitive glob matching PipeWire `node.name` or Klang virtual node ID.
    pub input_node: String,
    /// Optional case-insensitive glob matching input port name or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_port: Option<String>,
    /// Whether to maintain (`connect`) or disconnect (`block`) matching links.
    #[serde(default)]
    pub action: PatchbayRuleAction,
    /// Whether this rule starts enabled (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assign_app_params_remember_roundtrips_and_omits_when_none() {
        let omitted: AssignAppParams =
            serde_json::from_str(r#"{"app_node_id":42,"target":"comms"}"#).unwrap();
        assert_eq!(omitted.remember, None);
        let serialized_none = serde_json::to_string(&omitted).unwrap();
        assert!(
            !serialized_none.contains("remember"),
            "None should omit remember key: {serialized_none}"
        );

        let explicit_null: AssignAppParams =
            serde_json::from_str(r#"{"app_node_id":42,"target":"comms","remember":null}"#).unwrap();
        assert_eq!(explicit_null.remember, None);

        for flag in [true, false] {
            let params = AssignAppParams {
                app_node_id: NodeId(42),
                target: "comms".to_owned(),
                remember: Some(flag),
            };
            let json = serde_json::to_string(&params).unwrap();
            let decoded: AssignAppParams = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, params);
        }
    }
}
