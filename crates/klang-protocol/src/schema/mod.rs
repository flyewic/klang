//! Machine-readable JSON Schema (`system.schema`) and OpenRPC 1.3 export.
//!
//! Used by `klang` CLI completions, `cargo xtask schema` API doc generation, and third-party SDKs.

mod catalog;
mod openrpc;
#[cfg(test)]
mod tests;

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
