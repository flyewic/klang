//! Async Unix-domain socket client for `klangd`'s NDJSON JSON-RPC 2.0 `control.sock`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use klang_protocol::{
    ClientSource, EventNotification, HelloParams, HelloResult, MAX_LINE_BYTES, PROTOCOL_VERSION,
    RequestId, RpcOutcome, RpcRequest, RpcResponse, WireMessage, decode_line,
    default_control_socket_path, encode_line, methods::method,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::error::{ClientError, Result};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_CHANNEL_CAPACITY: usize = 256;
const OUTBOUND_CHANNEL_CAPACITY: usize = 128;

type PendingMap = Arc<Mutex<HashMap<RequestId, oneshot::Sender<RpcResponse>>>>;
type EventBus = Arc<Mutex<Option<broadcast::Sender<EventNotification>>>>;

/// Configuration for connecting [`KlangClient`] to `klangd`.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Path to `klangd`'s `control.sock`.
    pub socket_path: PathBuf,
    /// Human-readable client identifier sent in `system.hello`.
    pub client_name: String,
    /// Source attribution tag recorded in `klangd` undo history and events.
    pub source: ClientSource,
    /// Timeout applied to individual RPC calls.
    pub request_timeout: Duration,
}

impl ClientConfig {
    /// Creates a [`ClientConfig`] targeting the default `$XDG_RUNTIME_DIR/klang/control.sock`.
    pub fn new(client_name: impl Into<String>, source: ClientSource) -> Self {
        Self {
            socket_path: default_control_socket_path(),
            client_name: client_name.into(),
            source,
            request_timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Overrides the control socket path.
    #[must_use]
    pub fn with_socket_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.socket_path = path.into();
        self
    }

    /// Overrides the per-request RPC timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }
}

/// Multiplexed async client for `klangd`'s `control.sock`.
///
/// Supports concurrent RPC calls and live `events.subscribe` push notifications over a
/// single Unix-domain socket connection. Cheap to clone via internal `Arc` handles.
#[derive(Debug, Clone)]
pub struct KlangClient {
    outbound: mpsc::Sender<String>,
    pending: PendingMap,
    events: EventBus,
    next_id: Arc<AtomicI64>,
    request_timeout: Duration,
    hello: HelloResult,
}

impl KlangClient {
    /// Connects to `klangd` and completes the `system.hello` handshake.
    ///
    /// # Errors
    /// Returns [`ClientError`] if the socket cannot be opened or the handshake fails.
    pub async fn connect(config: ClientConfig) -> Result<Self> {
        let stream = UnixStream::connect(&config.socket_path).await?;
        crate::verify_peer_uid(&stream)?;
        let (read_half, write_half) = stream.into_split();

        let (outbound_tx, outbound_rx) = mpsc::channel::<String>(OUTBOUND_CHANNEL_CAPACITY);
        let (events_tx, _) = broadcast::channel::<EventNotification>(EVENT_CHANNEL_CAPACITY);
        let events: EventBus = Arc::new(Mutex::new(Some(events_tx.clone())));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

        tokio::spawn(writer_task(write_half, outbound_rx));
        tokio::spawn(reader_task(
            read_half,
            Arc::clone(&pending),
            events_tx,
            Arc::clone(&events),
        ));

        let placeholder_hello = HelloResult {
            protocol: PROTOCOL_VERSION.to_owned(),
            daemon_version: String::new(),
            revision: klang_protocol::Revision::default(),
            capabilities: Vec::new(),
        };

        let mut client = Self {
            outbound: outbound_tx,
            pending,
            events,
            next_id: Arc::new(AtomicI64::new(1)),
            request_timeout: config.request_timeout,
            hello: placeholder_hello,
        };

        let hello_params = HelloParams {
            protocol: PROTOCOL_VERSION.to_owned(),
            client: config.client_name,
            source: config.source,
        };
        let hello: HelloResult = client.call(method::SYSTEM_HELLO, &hello_params).await?;
        client.hello = hello;

        Ok(client)
    }

    /// Returns the [`HelloResult`] negotiated during [`Self::connect`].
    pub const fn hello(&self) -> &HelloResult {
        &self.hello
    }

    /// Creates a new receiver for `events.notify` push notifications from `klangd`.
    ///
    /// Call [`Self::subscribe`] to ask `klangd` which topics to stream. If the
    /// underlying socket has already disconnected, the returned receiver yields
    /// `RecvError::Closed` immediately.
    pub fn events(&self) -> broadcast::Receiver<EventNotification> {
        if let Ok(guard) = self.events.lock()
            && let Some(tx) = guard.as_ref()
        {
            return tx.subscribe();
        }
        let (_tx, rx) = broadcast::channel(1);
        rx
    }

    /// Sends a typed JSON-RPC 2.0 request with `params` and decodes the response as `R`.
    ///
    /// # Errors
    /// Returns [`ClientError`] on transport, timeout, protocol, JSON, or daemon RPC errors.
    pub async fn call<P: Serialize + Sync, R: DeserializeOwned>(
        &self,
        method_name: &str,
        params: &P,
    ) -> Result<R> {
        let id = RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let request = RpcRequest::new(id.clone(), method_name, params)?;
        self.send_request(id, &request).await
    }

    /// Sends a JSON-RPC 2.0 request without parameters and decodes the response as `R`.
    ///
    /// # Errors
    /// Returns [`ClientError`] on transport, timeout, protocol, JSON, or daemon RPC errors.
    pub async fn call_no_params<R: DeserializeOwned>(&self, method_name: &str) -> Result<R> {
        let id = RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let request = RpcRequest::without_params(id.clone(), method_name);
        self.send_request(id, &request).await
    }

    /// Sends a JSON-RPC 2.0 request with `params` expecting a `null` / void result.
    ///
    /// # Errors
    /// Returns [`ClientError`] on transport, timeout, protocol, or daemon RPC errors.
    pub async fn call_void<P: Serialize + Sync>(
        &self,
        method_name: &str,
        params: &P,
    ) -> Result<()> {
        let _value: Value = self.call(method_name, params).await?;
        Ok(())
    }

    async fn send_request<R: DeserializeOwned>(
        &self,
        id: RequestId,
        request: &RpcRequest,
    ) -> Result<R> {
        let encoded = encode_line(request)?;
        let (tx, rx) = oneshot::channel();

        {
            let mut guard = self
                .pending
                .lock()
                .map_err(|_err| ClientError::Disconnected)?;
            guard.insert(id.clone(), tx);
        }

        let response = match tokio::time::timeout(self.request_timeout, async {
            self.outbound
                .send(encoded)
                .await
                .map_err(|_err| ClientError::Disconnected)?;
            rx.await.map_err(|_closed| ClientError::Disconnected)
        })
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(err)) => {
                self.remove_pending(&id);
                return Err(err);
            }
            Err(_elapsed) => {
                self.remove_pending(&id);
                return Err(ClientError::Timeout(self.request_timeout));
            }
        };

        response.validate()?;
        match response.outcome {
            RpcOutcome::Result(value) => Ok(serde_json::from_value(value)?),
            RpcOutcome::Error(err) => Err(ClientError::Rpc(err)),
        }
    }

    fn remove_pending(&self, id: &RequestId) {
        if let Ok(mut guard) = self.pending.lock() {
            guard.remove(id);
        }
    }
}

async fn writer_task(mut writer: OwnedWriteHalf, mut rx: mpsc::Receiver<String>) {
    while let Some(line) = rx.recv().await {
        if writer.write_all(line.as_bytes()).await.is_err() {
            break;
        }
        if writer.flush().await.is_err() {
            break;
        }
    }
}

async fn reader_task(
    read_half: OwnedReadHalf,
    pending: PendingMap,
    events_tx: broadcast::Sender<EventNotification>,
    events_bus: EventBus,
) {
    let mut reader = BufReader::new(read_half);
    let max_read = u64::try_from(MAX_LINE_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf = Vec::new();

    loop {
        buf.clear();
        let read_result = (&mut reader)
            .take(max_read)
            .read_until(b'\n', &mut buf)
            .await;
        match read_result {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if buf.len() > MAX_LINE_BYTES {
                    break;
                }
                let Ok(line) = std::str::from_utf8(&buf) else {
                    break;
                };
                let Ok(msg) = decode_line::<WireMessage>(line) else {
                    continue;
                };
                match msg {
                    WireMessage::Response(response) => {
                        if let Some(id) = response.id.clone()
                            && let Ok(mut guard) = pending.lock()
                            && let Some(tx) = guard.remove(&id)
                        {
                            drop(tx.send(response));
                        }
                    }
                    WireMessage::Notification(notification)
                        if notification.method == method::EVENTS_NOTIFY =>
                    {
                        if let Ok(event) =
                            serde_json::from_value::<EventNotification>(notification.params)
                        {
                            drop(events_tx.send(event));
                        }
                    }
                    WireMessage::Notification(_) | WireMessage::Request(_) => {}
                }
            }
        }
    }

    // Wake all in-flight callers and event subscribers immediately on disconnect.
    if let Ok(mut guard) = pending.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = events_bus.lock() {
        *guard = None;
    }
    drop(events_tx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn send_request_times_out_when_outbound_queue_is_full() {
        let (outbound_tx, _outbound_rx) = mpsc::channel::<String>(1);
        outbound_tx.try_send("occupied\n".to_owned()).unwrap();

        let (events_tx, _) = broadcast::channel::<EventNotification>(1);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let timeout = Duration::from_millis(50);

        let client = KlangClient {
            outbound: outbound_tx,
            pending: Arc::clone(&pending),
            events: Arc::new(Mutex::new(Some(events_tx))),
            next_id: Arc::new(AtomicI64::new(1)),
            request_timeout: timeout,
            hello: HelloResult {
                protocol: PROTOCOL_VERSION.to_owned(),
                daemon_version: String::new(),
                revision: klang_protocol::Revision::default(),
                capabilities: Vec::new(),
            },
        };

        let err = tokio::time::timeout(Duration::from_secs(1), client.status())
            .await
            .expect("RPC call should honor request_timeout even when outbound queue is full")
            .unwrap_err();
        assert!(matches!(err, ClientError::Timeout(d) if d == timeout));
        assert!(pending.lock().unwrap().is_empty());
    }
}
