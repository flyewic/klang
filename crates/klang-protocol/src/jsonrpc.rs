//! NDJSON JSON-RPC 2.0 control-plane envelope and line framing.

use std::io::{BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ProtocolError, Result, RpcError, RpcErrorCode};

/// JSON-RPC protocol version tag (`"2.0"`).
pub const JSONRPC_VERSION: &str = "2.0";

/// Maximum allowed size of a single NDJSON control-plane message (4 MiB).
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// JSON-RPC 2.0 request/response correlation ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    /// Signed integer request ID (supports full JSON-RPC integer range).
    Number(i64),
    /// String request ID.
    String(String),
}

impl From<i64> for RequestId {
    fn from(value: i64) -> Self {
        Self::Number(value)
    }
}

impl From<u32> for RequestId {
    fn from(value: u32) -> Self {
        Self::Number(i64::from(value))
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

    /// Builds a JSON-RPC 2.0 request with an optional pre-serialized JSON `params` value.
    pub fn with_params(
        id: impl Into<RequestId>,
        method: impl Into<String>,
        params: Option<Value>,
    ) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params,
        }
    }

    /// Deserializes `self.params` (defaulting an omitted field to `{}`) into `T`, mapping any
    /// serde failure to [`RpcErrorCode::INVALID_PARAMS`].
    ///
    /// # Errors
    /// Returns [`RpcError`] with [`RpcErrorCode::INVALID_PARAMS`] if deserialization fails.
    pub fn parse_params<T: DeserializeOwned>(&self) -> std::result::Result<T, RpcError> {
        let res = match self.params.as_ref() {
            Some(val) => T::deserialize(val),
            None => T::deserialize(Value::Object(serde_json::Map::new())),
        };
        res.map_err(|err| RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()))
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

/// Mutually exclusive JSON-RPC 2.0 response payload (`result` OR `error`).
///
/// Preserves `"result": null` as `RpcOutcome::Result(Value::Null)` and prevents
/// constructing or deserializing responses with neither or both fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcOutcome {
    /// Successful result payload (including JSON `null` for void RPCs).
    Result(Value),
    /// Structured JSON-RPC error object.
    Error(RpcError),
}

/// JSON-RPC 2.0 response sent from `klangd` to a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Matching request correlation identifier (`None` only for parse errors).
    pub id: Option<RequestId>,
    /// Mutually exclusive `result` or `error` field.
    #[serde(flatten)]
    pub outcome: RpcOutcome,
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
            outcome: RpcOutcome::Result(serde_json::to_value(result)?),
        })
    }

    /// Builds a successful JSON-RPC 2.0 response from a pre-serialized JSON [`Value`].
    pub fn ok_value(id: impl Into<RequestId>, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id.into()),
            outcome: RpcOutcome::Result(result),
        }
    }

    /// Serializes `result` into a successful JSON-RPC 2.0 response, falling back to an
    /// [`RpcErrorCode::INTERNAL_ERROR`] error response if serialization fails.
    pub fn from_serializable<R: Serialize>(id: impl Into<RequestId>, result: &R) -> Self {
        let id = id.into();
        match serde_json::to_value(result) {
            Ok(val) => Self::ok_value(id, val),
            Err(err) => Self::err(
                Some(id),
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()),
            ),
        }
    }

    /// Builds a successful void JSON-RPC 2.0 response (`"result": null`).
    pub fn ok_null(id: impl Into<RequestId>) -> Self {
        Self::ok_value(id, Value::Null)
    }

    /// Builds an error JSON-RPC 2.0 response.
    pub fn err(id: Option<RequestId>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            outcome: RpcOutcome::Error(error),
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

/// JSON-RPC 2.0 server-to-client push notification (strictly rejects an `id` field).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
/// 2. `Notification` requires `method` and strictly forbids `id` (`deny_unknown_fields`).
/// 3. `Response` requires exactly one of `result` or `error` (via [`RpcOutcome`]).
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
        let req = RpcRequest::new(-7_i64, "system.status", &serde_json::json!({})).unwrap();
        let res = RpcResponse::ok(-7_i64, &serde_json::json!({ "ok": true })).unwrap();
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
    fn preserves_null_result_and_rejects_empty_response() {
        let null_res = RpcResponse::ok_null(42_i64);
        let line = encode_line(&null_res).unwrap();
        assert!(line.contains("\"result\":null"));
        let decoded: RpcResponse = decode_line(&line).unwrap();
        assert_eq!(decoded, null_res);

        // Response with neither result nor error must fail to deserialize.
        let invalid = r#"{"jsonrpc":"2.0","id":1}"#;
        assert!(decode_line::<RpcResponse>(invalid).is_err());

        // Request with null id must not silently fall through to Notification.
        let null_id_req = r#"{"jsonrpc":"2.0","id":null,"method":"system.status","params":{}}"#;
        assert!(decode_line::<WireMessage>(null_id_req).is_err());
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

#[cfg(test)]
mod prop_tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Any line a peer sends is rejected or accepted, never a panic.
        #[test]
        fn decode_line_never_panics(line in "\\PC{0,256}") {
            drop(decode_line::<RpcRequest>(&line));
            drop(decode_line::<RpcResponse>(&line));
        }

        /// Requests survive the wire unchanged, whatever the method name and id.
        #[test]
        fn requests_roundtrip_through_a_line(method in "[a-z]{1,12}(\\.[a-z_]{1,12}){0,2}", id in any::<i64>()) {
            let req = RpcRequest::new(RequestId::Number(id), method, &serde_json::json!({ "gain_db": -3.5 })).unwrap();
            let line = encode_line(&req).unwrap();
            prop_assert!(!line.trim_end().contains('\n'), "one request per line");
            let back: RpcRequest = decode_line(&line).unwrap();
            prop_assert_eq!(back, req);
        }
    }
}
