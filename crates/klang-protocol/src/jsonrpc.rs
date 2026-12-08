//! NDJSON JSON-RPC 2.0 control-plane envelope and line framing.

use std::io::{BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ProtocolError, Result, RpcError};

/// JSON-RPC protocol version tag (`"2.0"`).
pub const JSONRPC_VERSION: &str = "2.0";

/// Maximum allowed size of a single NDJSON control-plane message (4 MiB).
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// JSON-RPC 2.0 request/response correlation ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric request ID.
    Number(u64),
    /// String request ID.
    String(String),
}

impl From<u64> for RequestId {
    fn from(value: u64) -> Self {
        Self::Number(value)
    }
}

impl From<String> for RequestId {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// JSON-RPC 2.0 request sent from a client to `klangd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    /// Must be `"2.0"`.
    pub jsonrpc: String,
    /// Correlation identifier echoed in the matching [`RpcResponse`].
    pub id: RequestId,
    /// Dot-namespaced method name (e.g. `"system.hello"`, `"mixer.set_gain"`).
    pub method: String,
    /// Optional structured parameters object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl RpcRequest {
    /// Builds a JSON-RPC 2.0 request with serialized `params`.
    ///
    /// # Errors
    /// Returns [`ProtocolError::Json`] if `params` cannot be serialized to JSON.
    pub fn new<P: Serialize>(
        id: impl Into<RequestId>,
        method: impl Into<String>,
        params: &P,
    ) -> Result<Self> {
        Ok(Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params: Some(serde_json::to_value(params)?),
        })
    }

    /// Builds a JSON-RPC 2.0 request without parameters.
    pub fn without_params(id: impl Into<RequestId>, method: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params: None,
        }
    }

    /// Validates that the `jsonrpc` version field equals `"2.0"`.
    ///
    /// # Errors
    /// Returns [`ProtocolError::InvalidJsonRpcVersion`] if `jsonrpc != "2.0"`.
    pub fn validate(&self) -> Result<()> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(ProtocolError::InvalidJsonRpcVersion(self.jsonrpc.clone()));
        }
        Ok(())
    }
}

/// JSON-RPC 2.0 response sent from `klangd` to a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Matching request correlation identifier (`None` only for parse errors).
    pub id: Option<RequestId>,
    /// Successful result payload (mutually exclusive with `error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error object (mutually exclusive with `result`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    /// Builds a successful JSON-RPC 2.0 response.
    ///
    /// # Errors
    /// Returns [`ProtocolError::Json`] if `result` cannot be serialized to JSON.
    pub fn ok<R: Serialize>(id: impl Into<RequestId>, result: &R) -> Result<Self> {
        Ok(Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id.into()),
            result: Some(serde_json::to_value(result)?),
            error: None,
        })
    }

    /// Builds an error JSON-RPC 2.0 response.
    pub fn err(id: Option<RequestId>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Validates that `jsonrpc == "2.0"`.
    ///
    /// # Errors
    /// Returns [`ProtocolError::InvalidJsonRpcVersion`] if `jsonrpc != "2.0"`.
    pub fn validate(&self) -> Result<()> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(ProtocolError::InvalidJsonRpcVersion(self.jsonrpc.clone()));
        }
        Ok(())
    }
}

/// JSON-RPC 2.0 server-to-client push notification (no `id` field).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcNotification {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Notification method name (e.g. `"events.notify"`).
    pub method: String,
    /// Structured event payload.
    pub params: Value,
}

impl RpcNotification {
    /// Builds a JSON-RPC 2.0 notification with serialized `params`.
    ///
    /// # Errors
    /// Returns [`ProtocolError::Json`] if `params` cannot be serialized to JSON.
    pub fn new<P: Serialize>(method: impl Into<String>, params: &P) -> Result<Self> {
        Ok(Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params: serde_json::to_value(params)?,
        })
    }
}

/// Any single NDJSON frame exchanged over `control.sock`.
///
/// Variant order is significant for `#[serde(untagged)]`:
/// 1. `Request` requires both `id` and `method`.
/// 2. `Notification` requires `method` (without `id`).
/// 3. `Response` matches objects carrying `result` or `error` (without `method`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WireMessage {
    /// Client → daemon request (has `id` and `method`).
    Request(RpcRequest),
    /// Daemon → client push notification (has `method`, no `id`).
    Notification(RpcNotification),
    /// Daemon → client response (has `id` and `result` or `error`).
    Response(RpcResponse),
}

/// Encodes `value` as a single compact NDJSON line terminated by `\n`.
///
/// # Errors
/// Returns [`ProtocolError::Json`] on serialization failure or
/// [`ProtocolError::MessageTooLarge`] if the encoded line exceeds [`MAX_LINE_BYTES`].
pub fn encode_line<T: Serialize>(value: &T) -> Result<String> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtocolError::MessageTooLarge {
            size: line.len(),
            max: MAX_LINE_BYTES,
        });
    }
    Ok(line)
}

/// Decodes a single NDJSON line (with or without trailing `\n`/`\r\n`).
///
/// # Errors
/// Returns [`ProtocolError::MessageTooLarge`] if `line.len() > MAX_LINE_BYTES` or
/// [`ProtocolError::Json`] if JSON parsing fails.
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ProtocolError::MessageTooLarge {
            size: line.len(),
            max: MAX_LINE_BYTES,
        });
    }
    Ok(serde_json::from_str(line.trim_end_matches(['\r', '\n']))?)
}

/// Writes `value` as a single NDJSON line to `writer` and flushes.
///
/// # Errors
/// Returns [`ProtocolError`] on encoding, size limit, or I/O failure.
pub fn write_line<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<()> {
    let line = encode_line(value)?;
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Reads and decodes one bounded NDJSON line from `reader`.
///
/// Caps bytes buffered to [`MAX_LINE_BYTES`] + 1 so a misbehaving peer cannot exhaust memory.
///
/// # Errors
/// Returns [`ProtocolError::UnexpectedEof`] on EOF before any bytes are read,
/// [`ProtocolError::MessageTooLarge`] if a line exceeds [`MAX_LINE_BYTES`], or
/// [`ProtocolError::Json`] / [`ProtocolError::Io`] on decode or I/O failure.
pub fn read_line<R: BufRead, T: DeserializeOwned>(reader: &mut R) -> Result<T> {
    use std::io::Read as _;

    let mut buf = Vec::new();
    let max_read = u64::try_from(MAX_LINE_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    let n = reader.take(max_read).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Err(ProtocolError::UnexpectedEof);
    }
    if buf.len() > MAX_LINE_BYTES {
        return Err(ProtocolError::MessageTooLarge {
            size: buf.len(),
            max: MAX_LINE_BYTES,
        });
    }
    let line = std::str::from_utf8(&buf).map_err(|err| {
        ProtocolError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })?;
    decode_line(line)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::error::RpcErrorCode;

    #[test]
    fn request_response_and_notification_roundtrip_over_ndjson() {
        let req = RpcRequest::new(1_u64, "system.status", &serde_json::json!({})).unwrap();
        let res = RpcResponse::ok(1_u64, &serde_json::json!({ "ok": true })).unwrap();
        let notif = RpcNotification::new("events.notify", &serde_json::json!({ "topic": "graph" }))
            .unwrap();

        let mut wire = Vec::new();
        write_line(&mut wire, &WireMessage::Request(req.clone())).unwrap();
        write_line(&mut wire, &WireMessage::Response(res.clone())).unwrap();
        write_line(&mut wire, &WireMessage::Notification(notif.clone())).unwrap();

        let mut cursor = Cursor::new(wire);
        let decoded_request: WireMessage = read_line(&mut cursor).unwrap();
        let decoded_response: WireMessage = read_line(&mut cursor).unwrap();
        let decoded_notification: WireMessage = read_line(&mut cursor).unwrap();

        assert_eq!(decoded_request, WireMessage::Request(req));
        assert_eq!(decoded_response, WireMessage::Response(res));
        assert_eq!(decoded_notification, WireMessage::Notification(notif));
        assert!(matches!(
            read_line::<_, WireMessage>(&mut cursor),
            Err(ProtocolError::UnexpectedEof)
        ));
    }

    #[test]
    fn rejects_invalid_jsonrpc_version() {
        let req = RpcRequest {
            jsonrpc: "1.0".to_owned(),
            id: RequestId::Number(1),
            method: "system.status".to_owned(),
            params: None,
        };
        assert!(matches!(
            req.validate(),
            Err(ProtocolError::InvalidJsonRpcVersion(_))
        ));
    }

    #[test]
    fn error_response_roundtrip() {
        let res = RpcResponse::err(
            Some(RequestId::from("abc")),
            RpcError::new(RpcErrorCode::NOT_FOUND, "missing node"),
        );
        let line = encode_line(&res).unwrap();
        assert!(line.ends_with('\n'));
        let decoded: RpcResponse = decode_line(&line).unwrap();
        assert_eq!(decoded, res);
    }
}
