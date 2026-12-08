//! Machine-readable JSON Schema export for `system.schema`.
//!
//! Used by `klang` CLI completions, `klang mcp` tool validation, and third-party SDKs.

use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::PROTOCOL_VERSION;
use crate::methods::{
    AddEffectParams, AddRuleParams, AppStreamInfo, AssignAppParams, AudioStatus, BatchParams,
    CreateVirtualParams, DaemonSnapshot, DeleteVirtualParams, DspSlot, HelloParams, HelloResult,
    HistoryEntry, ImportAutoEqParams, LinkInfo, LinkParams, ListNodesParams, ListPortsParams,
    ListPresetsParams, LoadPresetParams, NodeInfo, PortInfo, ProfileNameParams, ProfileSummary,
    RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams, RoutingRule, SavePresetParams,
    SetBypassParams, SetDefaultParams, SetGainParams, SetNodeVolumeParams, SetPanParams,
    SetSendParams, SubscribeParams, TargetNodeParams, ToggleTargetParams, UndoRedoParams,
    UnlinkParams, UpdateEffectParams, UpdateVirtualParams, VirtualNodeInfo, method,
};

/// Schema entry describing one JSON-RPC method exposed by `klangd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MethodSchema {
    /// Canonical dot-namespaced RPC method name (e.g. `"mixer.set_gain"`).
    pub method: String,
    /// JSON Schema for the method's `params` object (`None` if no params).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// JSON Schema for the method's `result` payload (`None` if `null`/void).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// Top-level payload returned by `system.schema`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProtocolSchema {
    /// Wire protocol version string (e.g. `"1.0"`).
    pub protocol: String,
    /// Complete catalog of RPC methods and their JSON Schemas.
    pub methods: Vec<MethodSchema>,
}

fn schema_value<T: JsonSchema>() -> Value {
    serde_json::to_value(schema_for!(T)).unwrap_or(Value::Null)
}

fn entry(name: &str, params: Option<Value>, result: Option<Value>) -> MethodSchema {
    MethodSchema {
        method: name.to_owned(),
        params,
        result,
    }
}

/// Builds the complete machine-readable [`ProtocolSchema`] for `system.schema`.
#[expect(
    clippy::too_many_lines,
    reason = "declarative catalog of all RPC method schemas"
)]
pub fn protocol_schema() -> ProtocolSchema {
    ProtocolSchema {
        protocol: PROTOCOL_VERSION.to_owned(),
        methods: vec![
            // system.*
            entry(
                method::SYSTEM_HELLO,
                Some(schema_value::<HelloParams>()),
                Some(schema_value::<HelloResult>()),
            ),
            entry(
                method::SYSTEM_STATUS,
                None,
                Some(schema_value::<AudioStatus>()),
            ),
            entry(method::SYSTEM_SCHEMA, None, None),
            entry(
                method::SYSTEM_SNAPSHOT,
                None,
                Some(schema_value::<DaemonSnapshot>()),
            ),
            // graph.*
            entry(
                method::GRAPH_LIST_NODES,
                Some(schema_value::<ListNodesParams>()),
                Some(schema_value::<Vec<NodeInfo>>()),
            ),
            entry(
                method::GRAPH_LIST_PORTS,
                Some(schema_value::<ListPortsParams>()),
                Some(schema_value::<Vec<PortInfo>>()),
            ),
            entry(
                method::GRAPH_LIST_LINKS,
                None,
                Some(schema_value::<Vec<LinkInfo>>()),
            ),
            entry(
                method::GRAPH_LINK,
                Some(schema_value::<LinkParams>()),
                Some(schema_value::<Vec<LinkInfo>>()),
            ),
            entry(
                method::GRAPH_UNLINK,
                Some(schema_value::<UnlinkParams>()),
                None,
            ),
            entry(
                method::GRAPH_SET_DEFAULT,
                Some(schema_value::<SetDefaultParams>()),
                None,
            ),
            entry(
                method::GRAPH_SET_NODE_VOLUME,
                Some(schema_value::<SetNodeVolumeParams>()),
                None,
            ),
            // virtual.*
            entry(
                method::VIRTUAL_CREATE,
                Some(schema_value::<CreateVirtualParams>()),
                Some(schema_value::<VirtualNodeInfo>()),
            ),
            entry(
                method::VIRTUAL_UPDATE,
                Some(schema_value::<UpdateVirtualParams>()),
                Some(schema_value::<VirtualNodeInfo>()),
            ),
            entry(
                method::VIRTUAL_DELETE,
                Some(schema_value::<DeleteVirtualParams>()),
                None,
            ),
            entry(
                method::VIRTUAL_LIST,
                None,
                Some(schema_value::<Vec<VirtualNodeInfo>>()),
            ),
            // route.*
            entry(
                method::ROUTE_LIST_APPS,
                None,
                Some(schema_value::<Vec<AppStreamInfo>>()),
            ),
            entry(
                method::ROUTE_ASSIGN_APP,
                Some(schema_value::<AssignAppParams>()),
                None,
            ),
            entry(
                method::ROUTE_RULES_LIST,
                None,
                Some(schema_value::<Vec<RoutingRule>>()),
            ),
            entry(
                method::ROUTE_RULES_ADD,
                Some(schema_value::<AddRuleParams>()),
                Some(schema_value::<RoutingRule>()),
            ),
            entry(
                method::ROUTE_RULES_REMOVE,
                Some(schema_value::<RemoveRuleParams>()),
                None,
            ),
            // mixer.*
            entry(
                method::MIXER_SET_GAIN,
                Some(schema_value::<SetGainParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_PAN,
                Some(schema_value::<SetPanParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_MUTE,
                Some(schema_value::<ToggleTargetParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_SOLO,
                Some(schema_value::<ToggleTargetParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_MONO,
                Some(schema_value::<ToggleTargetParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_SEND,
                Some(schema_value::<SetSendParams>()),
                None,
            ),
            // dsp.*
            entry(
                method::DSP_GET_CHAIN,
                Some(schema_value::<TargetNodeParams>()),
                Some(schema_value::<Vec<DspSlot>>()),
            ),
            entry(
                method::DSP_ADD_EFFECT,
                Some(schema_value::<AddEffectParams>()),
                Some(schema_value::<DspSlot>()),
            ),
            entry(
                method::DSP_UPDATE_EFFECT,
                Some(schema_value::<UpdateEffectParams>()),
                Some(schema_value::<DspSlot>()),
            ),
            entry(
                method::DSP_SET_BYPASS,
                Some(schema_value::<SetBypassParams>()),
                None,
            ),
            entry(
                method::DSP_REORDER,
                Some(schema_value::<ReorderEffectsParams>()),
                None,
            ),
            entry(
                method::DSP_REMOVE_EFFECT,
                Some(schema_value::<RemoveEffectParams>()),
                None,
            ),
            entry(
                method::DSP_IMPORT_AUTOEQ,
                Some(schema_value::<ImportAutoEqParams>()),
                Some(schema_value::<DspSlot>()),
            ),
            entry(
                method::DSP_EXPORT_AUTOEQ,
                Some(schema_value::<TargetNodeParams>()),
                Some(schema_value::<String>()),
            ),
            entry(
                method::DSP_PRESETS_LIST,
                Some(schema_value::<ListPresetsParams>()),
                Some(schema_value::<Vec<String>>()),
            ),
            entry(
                method::DSP_PRESETS_LOAD,
                Some(schema_value::<LoadPresetParams>()),
                None,
            ),
            entry(
                method::DSP_PRESETS_SAVE,
                Some(schema_value::<SavePresetParams>()),
                None,
            ),
            // profile.*
            entry(
                method::PROFILE_LIST,
                None,
                Some(schema_value::<Vec<ProfileSummary>>()),
            ),
            entry(
                method::PROFILE_LOAD,
                Some(schema_value::<ProfileNameParams>()),
                None,
            ),
            entry(
                method::PROFILE_SAVE,
                Some(schema_value::<ProfileNameParams>()),
                None,
            ),
            entry(
                method::PROFILE_DELETE,
                Some(schema_value::<ProfileNameParams>()),
                None,
            ),
            // history.*
            entry(
                method::HISTORY_BATCH,
                Some(schema_value::<BatchParams>()),
                Some(schema_value::<HistoryEntry>()),
            ),
            entry(
                method::HISTORY_UNDO,
                Some(schema_value::<UndoRedoParams>()),
                Some(schema_value::<Vec<HistoryEntry>>()),
            ),
            entry(
                method::HISTORY_REDO,
                Some(schema_value::<UndoRedoParams>()),
                Some(schema_value::<Vec<HistoryEntry>>()),
            ),
            entry(
                method::HISTORY_LIST,
                None,
                Some(schema_value::<Vec<HistoryEntry>>()),
            ),
            // events.*
            entry(
                method::EVENTS_SUBSCRIBE,
                Some(schema_value::<SubscribeParams>()),
                None,
            ),
            entry(
                method::EVENTS_UNSUBSCRIBE,
                Some(schema_value::<SubscribeParams>()),
                None,
            ),
        ],
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn protocol_schema_has_unique_methods_and_valid_json() {
        let schema = protocol_schema();
        assert_eq!(schema.protocol, PROTOCOL_VERSION);
        assert!(schema.methods.len() >= 40);

        let mut seen = HashSet::new();
        for entry in &schema.methods {
            assert!(
                seen.insert(entry.method.as_str()),
                "duplicate method in schema: {}",
                entry.method
            );
            if let Some(params) = &entry.params {
                assert!(
                    params.is_object(),
                    "params schema for {} must be object",
                    entry.method
                );
            }
        }

        let serialized = serde_json::to_string(&schema).unwrap();
        assert!(serialized.contains("\"minimum\":-1.0"));
        assert!(serialized.contains("\"maximum\":1.0"));
        let decoded: ProtocolSchema = serde_json::from_str(&serialized).unwrap();
        assert_eq!(decoded, schema);
    }
}
