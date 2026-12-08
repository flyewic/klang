//! Machine-readable JSON Schema (`system.schema`) and OpenRPC 1.3 export.
//!
//! Used by `klang` CLI completions, `cargo xtask schema` API doc generation, and third-party SDKs.

mod catalog;
mod openrpc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use catalog::protocol_schema;
pub use openrpc::openrpc_document;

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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::PROTOCOL_VERSION;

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
