//! Machine-readable JSON Schema (`system.schema`) and OpenRPC 1.3 export.
//!
//! Used by `klang` CLI completions, `cargo xtask schema` API doc generation, and third-party SDKs.

use std::collections::BTreeMap;

use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::PROTOCOL_VERSION;
use crate::error::RpcErrorCode;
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
    /// Short one-line description of what the method does.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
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

fn entry(name: &str, summary: &str, params: Option<Value>, result: Option<Value>) -> MethodSchema {
    MethodSchema {
        method: name.to_owned(),
        summary: summary.to_owned(),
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
                "Negotiate protocol version, register client metadata, and return capabilities and current revision.",
                Some(schema_value::<HelloParams>()),
                Some(schema_value::<HelloResult>()),
            ),
            entry(
                method::SYSTEM_STATUS,
                "Return live audio engine health, sample rate, quantum, latency, xruns, and active profile.",
                None,
                Some(schema_value::<AudioStatus>()),
            ),
            entry(
                method::SYSTEM_SCHEMA,
                "Return machine-readable JSON Schema for all RPC methods, params, and results.",
                None,
                Some(schema_value::<ProtocolSchema>()),
            ),
            entry(
                method::SYSTEM_SNAPSHOT,
                "Return a full authoritative state snapshot at the current revision.",
                None,
                Some(schema_value::<DaemonSnapshot>()),
            ),
            // graph.*
            entry(
                method::GRAPH_LIST_NODES,
                "List PipeWire nodes, optionally filtered by kind or Klang ownership.",
                Some(schema_value::<ListNodesParams>()),
                Some(schema_value::<Vec<NodeInfo>>()),
            ),
            entry(
                method::GRAPH_LIST_PORTS,
                "List ports for a single node or the entire PipeWire graph.",
                Some(schema_value::<ListPortsParams>()),
                Some(schema_value::<Vec<PortInfo>>()),
            ),
            entry(
                method::GRAPH_LIST_LINKS,
                "List active PipeWire links.",
                None,
                Some(schema_value::<Vec<LinkInfo>>()),
            ),
            entry(
                method::GRAPH_LINK,
                "Create a channel-matched link between two nodes or explicit port pairs.",
                Some(schema_value::<LinkParams>()),
                Some(schema_value::<Vec<LinkInfo>>()),
            ),
            entry(
                method::GRAPH_UNLINK,
                "Remove a link by ID or all links between two nodes.",
                Some(schema_value::<UnlinkParams>()),
                None,
            ),
            entry(
                method::GRAPH_SET_DEFAULT,
                "Set the system default sink or source via PipeWire default metadata.",
                Some(schema_value::<SetDefaultParams>()),
                None,
            ),
            entry(
                method::GRAPH_SET_NODE_VOLUME,
                "Set volume (dB) or mute state on any PipeWire node.",
                Some(schema_value::<SetNodeVolumeParams>()),
                None,
            ),
            // virtual.*
            entry(
                method::VIRTUAL_CREATE,
                "Create a Klang-managed virtual sink or virtual source.",
                Some(schema_value::<CreateVirtualParams>()),
                Some(schema_value::<VirtualNodeInfo>()),
            ),
            entry(
                method::VIRTUAL_UPDATE,
                "Rename or update display properties of a Klang-managed virtual node.",
                Some(schema_value::<UpdateVirtualParams>()),
                Some(schema_value::<VirtualNodeInfo>()),
            ),
            entry(
                method::VIRTUAL_DELETE,
                "Destroy a Klang-managed virtual sink or source and clean up its links.",
                Some(schema_value::<DeleteVirtualParams>()),
                None,
            ),
            entry(
                method::VIRTUAL_LIST,
                "List all Klang-managed virtual nodes and their live PipeWire IDs.",
                None,
                Some(schema_value::<Vec<VirtualNodeInfo>>()),
            ),
            // route.*
            entry(
                method::ROUTE_LIST_APPS,
                "List active application audio streams and their current routing target.",
                None,
                Some(schema_value::<Vec<AppStreamInfo>>()),
            ),
            entry(
                method::ROUTE_ASSIGN_APP,
                "Route an active app stream to a target sink or source, optionally persisting a rule.",
                Some(schema_value::<AssignAppParams>()),
                None,
            ),
            entry(
                method::ROUTE_RULES_LIST,
                "List persistent application auto-routing rules.",
                None,
                Some(schema_value::<Vec<RoutingRule>>()),
            ),
            entry(
                method::ROUTE_RULES_ADD,
                "Add a persistent application auto-routing rule.",
                Some(schema_value::<AddRuleParams>()),
                Some(schema_value::<RoutingRule>()),
            ),
            entry(
                method::ROUTE_RULES_REMOVE,
                "Remove a persistent auto-routing rule by ID.",
                Some(schema_value::<RemoveRuleParams>()),
                None,
            ),
            // mixer.*
            entry(
                method::MIXER_SET_GAIN,
                "Set node gain in dB (clamped to the daemon safety ceiling).",
                Some(schema_value::<SetGainParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_PAN,
                "Set stereo balance pan in [-1.0, 1.0].",
                Some(schema_value::<SetPanParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_MUTE,
                "Set or toggle mute state on a node.",
                Some(schema_value::<ToggleTargetParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_SOLO,
                "Set or toggle solo state on a node.",
                Some(schema_value::<ToggleTargetParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_MONO,
                "Set or toggle mono sum on a node.",
                Some(schema_value::<ToggleTargetParams>()),
                None,
            ),
            entry(
                method::MIXER_SET_SEND,
                "Enable, disable, or set per-send gain from a strip to an output bus.",
                Some(schema_value::<SetSendParams>()),
                None,
            ),
            // dsp.*
            entry(
                method::DSP_GET_CHAIN,
                "Inspect the ordered inline DSP chain on a Klang-managed node.",
                Some(schema_value::<TargetNodeParams>()),
                Some(schema_value::<Vec<DspSlot>>()),
            ),
            entry(
                method::DSP_ADD_EFFECT,
                "Append or insert a DSP effect into a node's chain.",
                Some(schema_value::<AddEffectParams>()),
                Some(schema_value::<DspSlot>()),
            ),
            entry(
                method::DSP_UPDATE_EFFECT,
                "Update parameters of an existing DSP effect slot.",
                Some(schema_value::<UpdateEffectParams>()),
                Some(schema_value::<DspSlot>()),
            ),
            entry(
                method::DSP_SET_BYPASS,
                "Bypass or enable a single effect slot or the entire node DSP chain.",
                Some(schema_value::<SetBypassParams>()),
                None,
            ),
            entry(
                method::DSP_REORDER,
                "Reorder effect slots in a node's DSP chain.",
                Some(schema_value::<ReorderEffectsParams>()),
                None,
            ),
            entry(
                method::DSP_REMOVE_EFFECT,
                "Remove an effect slot from a node's DSP chain.",
                Some(schema_value::<RemoveEffectParams>()),
                None,
            ),
            entry(
                method::DSP_IMPORT_AUTOEQ,
                "Parse and apply an AutoEQ / EqualizerAPO .txt profile to a node's Parametric EQ.",
                Some(schema_value::<ImportAutoEqParams>()),
                Some(schema_value::<DspSlot>()),
            ),
            entry(
                method::DSP_EXPORT_AUTOEQ,
                "Export a node's Parametric EQ to AutoEQ .txt format.",
                Some(schema_value::<TargetNodeParams>()),
                Some(schema_value::<String>()),
            ),
            entry(
                method::DSP_PRESETS_LIST,
                "List saved per-effect DSP presets.",
                Some(schema_value::<ListPresetsParams>()),
                Some(schema_value::<Vec<String>>()),
            ),
            entry(
                method::DSP_PRESETS_LOAD,
                "Load a saved preset into a DSP effect slot.",
                Some(schema_value::<LoadPresetParams>()),
                None,
            ),
            entry(
                method::DSP_PRESETS_SAVE,
                "Save a DSP effect slot's current parameters as a named preset.",
                Some(schema_value::<SavePresetParams>()),
                None,
            ),
            // profile.*
            entry(
                method::PROFILE_LIST,
                "List saved topology profiles.",
                None,
                Some(schema_value::<Vec<ProfileSummary>>()),
            ),
            entry(
                method::PROFILE_LOAD,
                "Switch active profile and reconcile PipeWire nodes, links, and DSP chains.",
                Some(schema_value::<ProfileNameParams>()),
                None,
            ),
            entry(
                method::PROFILE_SAVE,
                "Save the current live topology to a named profile.",
                Some(schema_value::<ProfileNameParams>()),
                None,
            ),
            entry(
                method::PROFILE_DELETE,
                "Delete a saved topology profile.",
                Some(schema_value::<ProfileNameParams>()),
                None,
            ),
            // history.*
            entry(
                method::HISTORY_BATCH,
                "Execute multiple mutations as a single atomic, undoable transaction.",
                Some(schema_value::<BatchParams>()),
                Some(schema_value::<HistoryEntry>()),
            ),
            entry(
                method::HISTORY_UNDO,
                "Revert the most recent transaction(s) on the unified undo stack.",
                Some(schema_value::<UndoRedoParams>()),
                Some(schema_value::<Vec<HistoryEntry>>()),
            ),
            entry(
                method::HISTORY_REDO,
                "Re-apply the most recently undone transaction(s).",
                Some(schema_value::<UndoRedoParams>()),
                Some(schema_value::<Vec<HistoryEntry>>()),
            ),
            entry(
                method::HISTORY_LIST,
                "List recent undo/redo history entries.",
                None,
                Some(schema_value::<Vec<HistoryEntry>>()),
            ),
            // events.*
            entry(
                method::EVENTS_SUBSCRIBE,
                "Subscribe to live push notifications for one or more topics.",
                Some(schema_value::<SubscribeParams>()),
                None,
            ),
            entry(
                method::EVENTS_UNSUBSCRIBE,
                "Unsubscribe from one or more live event topics.",
                Some(schema_value::<SubscribeParams>()),
                None,
            ),
        ],
    }
}

/// Builds a self-contained OpenRPC 1.3.2 document describing the `klangd` control API.
///
/// Shared `$defs` emitted by `schemars` are hoisted into `components.schemas` with
/// `#/components/schemas/...` references so the output is deduplicated and deterministic.
pub fn openrpc_document() -> Value {
    let catalog = protocol_schema();
    let mut component_schemas: BTreeMap<String, Value> = BTreeMap::new();
    let mut methods = Vec::with_capacity(catalog.methods.len());

    for item in catalog.methods {
        let tag = item.method.split('.').next().unwrap_or("system").to_owned();

        let (params, param_structure) = match item.params {
            None => (Vec::new(), "by-name"),
            Some(mut raw) => {
                hoist_defs(&mut raw, &mut component_schemas);
                rewrite_refs(&mut raw);
                strip_meta_fields(&mut raw);
                (extract_openrpc_params(raw), "by-name")
            }
        };

        let result_schema = match item.result {
            None => json!({ "type": "null" }),
            Some(mut raw) => {
                hoist_defs(&mut raw, &mut component_schemas);
                rewrite_refs(&mut raw);
                strip_meta_fields(&mut raw);
                // Hoist named top-level result structs into components.schemas too.
                maybe_hoist_named_object(raw, &mut component_schemas)
            }
        };

        methods.push(json!({
            "name": item.method,
            "summary": item.summary,
            "paramStructure": param_structure,
            "params": params,
            "result": {
                "name": "result",
                "schema": result_schema,
            },
            "tags": [{ "name": tag }],
        }));
    }

    let schemas_map: Map<String, Value> = component_schemas.into_iter().collect();

    json!({
        "openrpc": "1.3.2",
        "info": {
            "title": "klangd Control API",
            "version": catalog.protocol,
            "description": "NDJSON JSON-RPC 2.0 Unix-domain socket API served by klangd at $XDG_RUNTIME_DIR/klang/control.sock.",
            "license": {
                "name": "Apache-2.0",
                "url": "https://www.apache.org/licenses/LICENSE-2.0",
            },
        },
        "methods": methods,
        "components": {
            "schemas": Value::Object(schemas_map),
            "errors": standard_openrpc_errors(),
        },
    })
}

fn standard_openrpc_errors() -> Value {
    json!({
        "PARSE_ERROR": {
            "code": RpcErrorCode::PARSE_ERROR.0,
            "message": "Invalid JSON was received by the server.",
        },
        "INVALID_REQUEST": {
            "code": RpcErrorCode::INVALID_REQUEST.0,
            "message": "The JSON sent is not a valid JSON-RPC 2.0 request object.",
        },
        "METHOD_NOT_FOUND": {
            "code": RpcErrorCode::METHOD_NOT_FOUND.0,
            "message": "The requested method does not exist or is not available.",
        },
        "INVALID_PARAMS": {
            "code": RpcErrorCode::INVALID_PARAMS.0,
            "message": "Invalid method parameter(s).",
        },
        "INTERNAL_ERROR": {
            "code": RpcErrorCode::INTERNAL_ERROR.0,
            "message": "Internal daemon error.",
        },
        "NOT_FOUND": {
            "code": RpcErrorCode::NOT_FOUND.0,
            "message": "Unknown node, port, link, effect slot, rule, or profile.",
        },
        "REVISION_CONFLICT": {
            "code": RpcErrorCode::REVISION_CONFLICT.0,
            "message": "expected_revision did not match the current daemon revision.",
        },
        "SAFETY_LIMIT": {
            "code": RpcErrorCode::SAFETY_LIMIT.0,
            "message": "Parameter exceeded daemon safety guardrails (e.g. gain ceiling).",
        },
        "PIPEWIRE_UNAVAILABLE": {
            "code": RpcErrorCode::PIPEWIRE_UNAVAILABLE.0,
            "message": "Live PipeWire daemon disconnected or rejected the operation.",
        },
        "NOTHING_TO_UNDO": {
            "code": RpcErrorCode::NOTHING_TO_UNDO.0,
            "message": "Undo or redo stack is empty.",
        },
    })
}

fn hoist_defs(value: &mut Value, components: &mut BTreeMap<String, Value>) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    if let Some(Value::Object(defs)) = obj.remove("$defs") {
        for (name, mut def_schema) in defs {
            hoist_defs(&mut def_schema, components);
            rewrite_refs(&mut def_schema);
            strip_meta_fields(&mut def_schema);
            components.entry(name).or_insert(def_schema);
        }
    }
}

fn rewrite_refs(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(ref_str)) = map.get_mut("$ref")
                && let Some(rest) = ref_str.strip_prefix("#/$defs/")
            {
                *ref_str = format!("#/components/schemas/{rest}");
            }
            for v in map.values_mut() {
                rewrite_refs(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_refs(item);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn strip_meta_fields(value: &mut Value) {
    if let Some(map) = value.as_object_mut() {
        map.remove("$schema");
    }
}

fn maybe_hoist_named_object(mut raw: Value, components: &mut BTreeMap<String, Value>) -> Value {
    let Some(obj) = raw.as_object_mut() else {
        return raw;
    };
    if obj.get("type").and_then(Value::as_str) == Some("object")
        && let Some(title) = obj.get("title").and_then(Value::as_str).map(str::to_owned)
    {
        obj.remove("title");
        components.entry(title.clone()).or_insert(raw);
        return json!({ "$ref": format!("#/components/schemas/{title}") });
    }
    raw
}

fn extract_openrpc_params(raw: Value) -> Vec<Value> {
    let Value::Object(mut obj) = raw else {
        return Vec::new();
    };
    let required_set: Vec<String> = obj
        .remove("required")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();

    if let Some(Value::Object(properties)) = obj.remove("properties") {
        // Keep deterministic alphabetical order for generated OpenRPC params.
        let sorted: BTreeMap<String, Value> = properties.into_iter().collect();
        let mut descriptors = Vec::with_capacity(sorted.len());
        for (name, mut prop_schema) in sorted {
            let description = prop_schema
                .as_object_mut()
                .and_then(|m| m.remove("description"))
                .and_then(|v| v.as_str().map(str::to_owned));
            let is_required = required_set.iter().any(|r| r == &name);
            let mut desc = Map::new();
            desc.insert("name".to_owned(), Value::String(name));
            if let Some(text) = description {
                desc.insert("description".to_owned(), Value::String(text));
            }
            desc.insert("required".to_owned(), Value::Bool(is_required));
            desc.insert("schema".to_owned(), prop_schema);
            descriptors.push(Value::Object(desc));
        }
        return descriptors;
    }

    // Fallback for union/enum params (e.g. `UnlinkParams` with `oneOf`).
    let description = obj
        .remove("description")
        .and_then(|v| v.as_str().map(str::to_owned));
    let mut desc = Map::new();
    desc.insert("name".to_owned(), Value::String("params".to_owned()));
    if let Some(text) = description {
        desc.insert("description".to_owned(), Value::String(text));
    }
    desc.insert("required".to_owned(), Value::Bool(true));
    desc.insert("schema".to_owned(), Value::Object(obj));
    vec![Value::Object(desc)]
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
            assert!(
                !entry.summary.is_empty(),
                "missing summary for {}",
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

    #[test]
    fn openrpc_document_is_self_contained_and_has_no_unrewritten_defs() {
        let doc = openrpc_document();
        assert_eq!(doc["openrpc"], "1.3.2");
        assert_eq!(doc["info"]["version"], PROTOCOL_VERSION);
        assert!(doc["methods"].as_array().unwrap().len() >= 40);
        assert!(doc["components"]["schemas"].as_object().unwrap().len() >= 10);
        assert!(doc["components"]["errors"].as_object().unwrap().len() >= 10);

        let serialized = serde_json::to_string(&doc).unwrap();
        assert!(
            !serialized.contains("#/$defs/"),
            "all $defs refs should be rewritten to #/components/schemas/"
        );
        assert!(
            !serialized.contains("\"$defs\""),
            "all $defs blocks should be hoisted into components.schemas"
        );
        assert!(
            !serialized.contains("\"$schema\""),
            "meta $schema fields should be stripped from OpenRPC output"
        );

        let schemas = doc["components"]["schemas"].as_object().unwrap();
        let mut refs = Vec::new();
        collect_refs(&doc, &mut refs);
        assert!(refs.len() >= 10);
        for r in refs {
            let target = r
                .strip_prefix("#/components/schemas/")
                .expect("all $ref entries must target #/components/schemas/");
            assert!(
                schemas.contains_key(target),
                "dangling $ref in OpenRPC document: {r}"
            );
        }
    }

    fn collect_refs<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::Object(map) => {
                if let Some(r) = map.get("$ref").and_then(Value::as_str) {
                    out.push(r);
                }
                for v in map.values() {
                    collect_refs(v, out);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_refs(item, out);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
}
