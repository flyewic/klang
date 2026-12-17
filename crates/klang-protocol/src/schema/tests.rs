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

#[test]
fn openrpc_flattens_union_object_params() {
    let doc = openrpc_document();
    let methods = doc["methods"].as_array().unwrap();
    let unlink = methods
        .iter()
        .find(|method| method["name"] == "graph.unlink")
        .unwrap();
    let params = unlink["params"].as_array().unwrap();
    let names: Vec<&str> = params
        .iter()
        .filter_map(|param| param["name"].as_str())
        .collect();
    assert_eq!(names, vec!["input_node", "link_id", "output_node"]);
    assert!(
        params
            .iter()
            .all(|param| param["required"].as_bool() == Some(false))
    );
    assert!(
        params
            .iter()
            .all(|param| param["name"].as_str() != Some("params"))
    );
}

#[test]
fn openrpc_lists_broker_error_codes() {
    let doc = openrpc_document();
    let errors = doc["components"]["errors"].as_object().unwrap();
    for (name, code) in [
        ("SERVICE_UNAVAILABLE", -32_006),
        ("SERVICE_TIMEOUT", -32_007),
        ("NAMESPACE_CONFLICT", -32_008),
    ] {
        let error = errors.get(name).unwrap();
        assert_eq!(error["code"].as_i64(), Some(i64::from(code)));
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
