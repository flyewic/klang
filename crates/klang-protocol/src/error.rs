//! Protocol error types and standard JSON-RPC 2.0 error codes.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Result alias for `klang-protocol` operations.
pub type Result<T> = std::result::Result<T, ProtocolError>;

/// Errors produced when encoding, decoding, or validating wire messages.
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// Frame exceeded [`crate::MAX_LINE_BYTES`].
    #[error("message size {size} bytes exceeds maximum {max} bytes")]
    MessageTooLarge {
        /// Actual byte length.
        size: usize,
        /// Configured maximum byte length.
        max: usize,
    },

    /// Unexpected EOF before a complete NDJSON line was read.
    #[error("unexpected end of stream")]
    UnexpectedEof,

    /// JSON serialization or deserialization failed.
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),

    /// Underlying I/O error while reading or writing a line.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// Invalid domain value (e.g. non-finite decibels or out-of-range pan).
    #[error("invalid value for {field}: {reason}")]
    InvalidValue {
        /// Field or type name.
        field: &'static str,
        /// Human-readable validation failure reason.
        reason: String,
    },

    /// Unsupported JSON-RPC version string (must be `"2.0"`).
    #[error("unsupported jsonrpc version {0:?}; expected \"2.0\"")]
    InvalidJsonRpcVersion(String),

    /// Binary telemetry frame had an unexpected magic header.
    #[error("invalid telemetry magic 0x{found:04X}; expected 0x{expected:04X}")]
    InvalidTelemetryMagic {
        /// Magic bytes read from the stream.
        found: u16,
        /// Expected magic constant.
        expected: u16,
    },

    /// Binary telemetry frame had an unsupported version byte.
    #[error("unsupported telemetry version {found}; expected {expected}")]
    UnsupportedTelemetryVersion {
        /// Version byte read from the stream.
        found: u8,
        /// Expected version constant.
        expected: u8,
    },

    /// Binary telemetry frame was shorter than required by its header.
    #[error("truncated telemetry frame: expected {expected} bytes, got {actual}")]
    TruncatedTelemetryFrame {
        /// Expected total byte count.
        expected: usize,
        /// Actual bytes available.
        actual: usize,
    },
}

/// Standard JSON-RPC 2.0 and Klang-specific error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct RpcErrorCode(pub i32);

impl RpcErrorCode {
    /// Invalid JSON was received by the server (`-32700`).
    pub const PARSE_ERROR: Self = Self(-32_700);
    /// The JSON sent is not a valid Request object (`-32600`).
    pub const INVALID_REQUEST: Self = Self(-32_600);
    /// The method does not exist or is not available (`-32601`).
    pub const METHOD_NOT_FOUND: Self = Self(-32_601);
    /// Invalid method parameter(s) (`-32602`).
    pub const INVALID_PARAMS: Self = Self(-32_602);
    /// Internal JSON-RPC error (`-32603`).
    pub const INTERNAL_ERROR: Self = Self(-32_603);

    /// Unknown node, port, link, effect slot, rule, or profile (`-32001`).
    pub const NOT_FOUND: Self = Self(-32_001);
    /// `expected_revision` did not match the current daemon revision (`-32002`).
    pub const REVISION_CONFLICT: Self = Self(-32_002);
    /// Parameter exceeded safety guardrails, e.g. gain ceiling (`-32003`).
    pub const SAFETY_LIMIT: Self = Self(-32_003);
    /// Live PipeWire daemon disconnected or rejected operation (`-32004`).
    pub const PIPEWIRE_UNAVAILABLE: Self = Self(-32_004);
    /// Undo or redo stack is empty (`-32005`).
    pub const NOTHING_TO_UNDO: Self = Self(-32_005);
    /// Proxied service is disconnected, expired, or overloaded (`-32006`).
    pub const SERVICE_UNAVAILABLE: Self = Self(-32_006);
    /// Proxied service did not respond within its request timeout (`-32007`).
    pub const SERVICE_TIMEOUT: Self = Self(-32_007);
    /// Requested service namespace is reserved or already claimed (`-32008`).
    pub const NAMESPACE_CONFLICT: Self = Self(-32_008);

    /// Returns the raw integer JSON-RPC error code.
    pub const fn as_i32(self) -> i32 {
        self.0
    }
}

/// JSON-RPC 2.0 error object returned inside an error [`crate::RpcResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    /// Numeric error code.
    pub code: RpcErrorCode,
    /// Concise human-readable error message.
    pub message: String,
    /// Optional structured error details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Constructs a new [`RpcError`] without extra data.
    pub fn new(code: RpcErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Attaches structured JSON metadata to this error.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_error_roundtrips_with_and_without_data() {
        let simple = RpcError::new(RpcErrorCode::NOT_FOUND, "node 42 not found");
        let simple_json = serde_json::to_string(&simple).unwrap();
        assert!(!simple_json.contains("data"));
        let decoded_simple: RpcError = serde_json::from_str(&simple_json).unwrap();
        assert_eq!(decoded_simple, simple);

        let detailed = RpcError::new(RpcErrorCode::SAFETY_LIMIT, "gain exceeds ceiling")
            .with_data(serde_json::json!({ "max_db": 12.0 }));
        let detailed_json = serde_json::to_string(&detailed).unwrap();
        let decoded_detailed: RpcError = serde_json::from_str(&detailed_json).unwrap();
        assert_eq!(decoded_detailed, detailed);
    }
}
