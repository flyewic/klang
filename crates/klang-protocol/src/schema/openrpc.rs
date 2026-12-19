//! OpenRPC 1.3.2 document generation with `$defs` hoisting and ref rewriting.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::catalog::protocol_schema;
use crate::error::RpcErrorCode;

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
        "SERVICE_UNAVAILABLE": {
            "code": RpcErrorCode::SERVICE_UNAVAILABLE.0,
            "message": "Proxied service is disconnected, expired, or overloaded.",
        },
        "SERVICE_TIMEOUT": {
            "code": RpcErrorCode::SERVICE_TIMEOUT.0,
            "message": "Proxied service did not respond within its request timeout.",
        },
        "NAMESPACE_CONFLICT": {
            "code": RpcErrorCode::NAMESPACE_CONFLICT.0,
            "message": "Requested service namespace is reserved or already claimed.",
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
    if let Some(Value::Object(properties)) = obj.remove("properties") {
        let required_set = required_names(obj.get("required"));
        return params_from_properties(properties, &required_set);
    }

    // Untagged/union object params (e.g. `UnlinkParams`) are flattened into top-level
    // parameters instead of a synthetic nested `"params"` parameter.
    if let Some(variants) = obj
        .get("anyOf")
        .or_else(|| obj.get("oneOf"))
        .and_then(Value::as_array)
        && let Some(params) = flatten_object_union(variants)
    {
        return params;
    }

    // Fallback for non-object union/enum params.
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

fn required_names(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map_or_default(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn params_from_properties(properties: Map<String, Value>, required_set: &[String]) -> Vec<Value> {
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
    descriptors
}

struct UnionProperty {
    schema: Value,
    description: Option<String>,
    present: usize,
    required: bool,
}

fn flatten_object_union(variants: &[Value]) -> Option<Vec<Value>> {
    if variants.is_empty() {
        return None;
    }
    let variant_count = variants.len();
    let mut merged: BTreeMap<String, UnionProperty> = BTreeMap::new();
    for variant in variants {
        let obj = variant.as_object()?;
        if obj.get("type").and_then(Value::as_str) != Some("object") {
            return None;
        }
        let properties = obj.get("properties")?.as_object()?;
        let required = required_names(obj.get("required"));
        for (name, raw_schema) in properties {
            let mut schema = raw_schema.clone();
            let description = schema
                .as_object_mut()
                .and_then(|m| m.remove("description"))
                .and_then(|v| v.as_str().map(str::to_owned));
            let is_required = required.iter().any(|r| r == name);
            match merged.get_mut(name) {
                Some(existing) => {
                    if existing.schema != schema {
                        return None;
                    }
                    existing.present += 1;
                    existing.required &= is_required;
                    if existing.description.is_none() {
                        existing.description = description;
                    }
                }
                None => {
                    merged.insert(
                        name.clone(),
                        UnionProperty {
                            schema,
                            description,
                            present: 1,
                            required: is_required,
                        },
                    );
                }
            }
        }
    }
    if merged.is_empty() {
        return None;
    }
    let descriptors: Vec<Value> = merged
        .into_iter()
        .map(|(name, prop)| {
            let mut desc = Map::new();
            desc.insert("name".to_owned(), Value::String(name));
            if let Some(text) = prop.description {
                desc.insert("description".to_owned(), Value::String(text));
            }
            desc.insert(
                "required".to_owned(),
                Value::Bool(prop.required && prop.present == variant_count),
            );
            desc.insert("schema".to_owned(), prop.schema);
            Value::Object(desc)
        })
        .collect();
    Some(descriptors)
}
