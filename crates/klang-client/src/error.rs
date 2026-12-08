//! Error types for [`crate::KlangClient`] and [`crate::TelemetryClient`].

use std::time::Duration;

use klang_protocol::{ProtocolError, RpcError};
use thiserror::Error;

/// Result alias for `klang-client` operations.
pub type Result<T> = std::result::Result<T, ClientError>;

/// Errors returned by `klang-client`.
#[derive(Debug, Error)]
pub enum ClientError {
    /// Underlying Unix socket I/O failure.
    #[error("socket i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// Wire protocol framing or validation error.
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),

    /// JSON serialization/deserialization error on RPC params or results.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Structured JSON-RPC error returned by `klangd`.
    #[error("rpc error ({}): {}", .0.code.as_i32(), .0.message)]
    Rpc(RpcError),

    /// Connection closed before a response or frame arrived.
    #[error("disconnected from klangd")]
    Disconnected,

    /// RPC call exceeded the configured request timeout.
    #[error("rpc request timed out after {0:?}")]
    Timeout(Duration),

    /// Daemon returned an unexpected or mismatched response payload.
    #[error("unexpected response from klangd: {0}")]
    UnexpectedResponse(String),
}
