//! Async Unix-domain socket client for `klangd`'s NDJSON JSON-RPC 2.0 `control.sock`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use klang_protocol::{
    ClientSource, EventNotification, EventTopic, HelloParams, HelloResult, MAX_LINE_BYTES,
    PROTOCOL_VERSION, ProtocolError, PublishServiceEventParams, RegisterServiceParams,
    RegisteredServiceResult, RequestId, RpcOutcome, RpcRequest, RpcResponse, ServiceLeaseParams,
    WireMessage, decode_line, default_control_socket_path, encode_line, methods::method,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::error::{ClientError, Result};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_CHANNEL_CAPACITY: usize = 256;
const OUTBOUND_CHANNEL_CAPACITY: usize = 128;
const INCOMING_REQUEST_CAPACITY: usize = 64;

type PendingMap = Arc<Mutex<HashMap<RequestId, oneshot::Sender<RpcResponse>>>>;
type EventBus = Arc<Mutex<Option<broadcast::Sender<EventNotification>>>>;

#[derive(Debug)]
struct IncomingService {
    sender: mpsc::Sender<RpcRequest>,
    token: u64,
}

type IncomingRequestSink = Arc<Mutex<Option<IncomingService>>>;
static NEXT_SERVICE_TOKEN: AtomicU64 = AtomicU64::new(1);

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
    incoming_requests: IncomingRequestSink,
    next_id: Arc<AtomicI64>,
    request_timeout: Duration,
    hello: HelloResult,
}

/// Active service registration lease owned by an external addon connected via [`KlangClient`].
///
/// Automatically renews its TTL lease with `services.heartbeat` in the background and streams
/// proxied `<namespace>.*` requests from `klangd`.
#[derive(Debug)]
pub struct ServiceLease {
    client: KlangClient,
    registration: RegisteredServiceResult,
    requests: mpsc::Receiver<RpcRequest>,
    heartbeat_task: JoinHandle<()>,
    token: u64,
    unregister_on_drop: bool,
}

impl ServiceLease {
    /// Returns the opaque lease identifier assigned by `klangd`.
    pub fn lease_id(&self) -> &str {
        &self.registration.lease_id
    }

    /// Returns the full registration metadata returned by `services.register`.
    pub const fn registration(&self) -> &RegisteredServiceResult {
        &self.registration
    }

    /// Waits for the next proxied [`RpcRequest`] forwarded by `klangd`.
    ///
    /// Returns `None` once the underlying socket disconnects.
    pub async fn next_request(&mut self) -> Option<RpcRequest> {
        self.requests.recv().await
    }

    /// Sends a JSON-RPC response back to `klangd` for a proxied request.
    ///
    /// # Errors
    /// Returns [`ClientError`] if encoding or socket transmission fails.
    pub async fn respond(&self, response: &RpcResponse) -> Result<()> {
        self.client.send_response(response).await
    }

    /// Publishes an event on a topic declared during registration.
    ///
    /// # Errors
    /// Returns [`ClientError`] if the RPC fails.
    pub async fn publish_event(&self, topic: EventTopic, payload: Value) -> Result<()> {
        self.client
            .publish_service_event(&PublishServiceEventParams {
                lease_id: self.registration.lease_id.clone(),
                topic,
                payload,
            })
            .await
    }

    /// Stops the heartbeat task and calls `services.unregister` cleanly.
    ///
    /// # Errors
    /// Returns [`ClientError`] if `services.unregister` fails.
    pub async fn unregister(mut self) -> Result<()> {
        self.heartbeat_task.abort();
        self.unregister_on_drop = false;
        self.client
            .unregister_service(&ServiceLeaseParams {
                lease_id: self.registration.lease_id.clone(),
            })
            .await
    }
}

impl Drop for ServiceLease {
    fn drop(&mut self) {
        self.heartbeat_task.abort();
        clear_incoming_service_if_token(&self.client, self.token);
        if self.unregister_on_drop {
            let id = RequestId::Number(self.client.next_id.fetch_add(1, Ordering::Relaxed));
            if let Ok(request) = RpcRequest::new(
                id,
                method::SERVICES_UNREGISTER,
                &ServiceLeaseParams {
                    lease_id: self.registration.lease_id.clone(),
                },
            ) && let Ok(encoded) = encode_line(&request)
            {
                drop(self.client.outbound.try_send(encoded));
            }
        }
    }
}

fn clear_incoming_service_if_token(client: &KlangClient, token: u64) {
    if let Ok(mut guard) = client.incoming_requests.lock()
        && guard.as_ref().is_some_and(|svc| svc.token == token)
    {
        *guard = None;
    }
}

struct PendingEntryGuard<'a> {
    pending: &'a PendingMap,
    id: RequestId,
    armed: bool,
}

impl<'a> PendingEntryGuard<'a> {
    fn new(pending: &'a PendingMap, id: RequestId) -> Self {
        Self {
            pending,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingEntryGuard<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut guard) = self.pending.lock()
        {
            guard.remove(&self.id);
        }
    }
}

fn protocol_major(version: &str) -> Option<u64> {
    version
        .trim()
        .split(['-', '+'])
        .next()?
        .split('.')
        .next()?
        .parse()
        .ok()
}

fn validate_protocol_version(daemon_protocol: &str) -> Result<()> {
    let expected = protocol_major(PROTOCOL_VERSION);
    let actual = protocol_major(daemon_protocol);
    if expected.is_none() || actual != expected {
        return Err(ClientError::Protocol(ProtocolError::InvalidValue {
            field: "protocol",
            reason: format!(
                "daemon protocol {daemon_protocol:?} is incompatible with client protocol {PROTOCOL_VERSION:?}"
            ),
        }));
    }
    Ok(())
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
        let incoming_requests: IncomingRequestSink = Arc::new(Mutex::new(None));

        tokio::spawn(writer_task(write_half, outbound_rx));
        tokio::spawn(reader_task(
            read_half,
            Arc::clone(&pending),
            events_tx,
            Arc::clone(&events),
            Arc::clone(&incoming_requests),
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
            incoming_requests,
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
        validate_protocol_version(&hello.protocol)?;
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
        let mut pending_guard = PendingEntryGuard::new(&self.pending, id.clone());

        let response = match tokio::time::timeout(self.request_timeout, async {
            self.outbound
                .send(encoded)
                .await
                .map_err(|_err| ClientError::Disconnected)?;
            rx.await.map_err(|_closed| ClientError::Disconnected)
        })
        .await
        {
            Ok(Ok(response)) => {
                pending_guard.disarm();
                response
            }
            Ok(Err(err)) => return Err(err),
            Err(_elapsed) => return Err(ClientError::Timeout(self.request_timeout)),
        };

        response.validate()?;
        match response.outcome {
            RpcOutcome::Result(value) => Ok(serde_json::from_value(value)?),
            RpcOutcome::Error(err) => Err(ClientError::Rpc(err)),
        }
    }

    /// Sends a JSON-RPC 2.0 response frame back to `klangd` (used by registered services
    /// replying to proxied requests).
    ///
    /// # Errors
    /// Returns [`ClientError`] on encoding or transport failure.
    pub async fn send_response(&self, response: &RpcResponse) -> Result<()> {
        let encoded = encode_line(response)?;
        self.outbound
            .send(encoded)
            .await
            .map_err(|_err| ClientError::Disconnected)
    }

    /// Registers an external service namespace on this connection, starts automatic TTL lease
    /// heartbeats (`ttl_secs / 3`), and returns a [`ServiceLease`] streaming proxied requests.
    ///
    /// # Errors
    /// Returns [`ClientError`] if `services.register` fails or the socket disconnects.
    pub async fn register_service(&self, params: &RegisterServiceParams) -> Result<ServiceLease> {
        let (req_tx, req_rx) = mpsc::channel::<RpcRequest>(INCOMING_REQUEST_CAPACITY);
        let token = NEXT_SERVICE_TOKEN.fetch_add(1, Ordering::Relaxed);
        {
            let mut guard = self
                .incoming_requests
                .lock()
                .map_err(|_err| ClientError::Disconnected)?;
            if guard.as_ref().is_some_and(|svc| !svc.sender.is_closed()) {
                return Err(ClientError::Rpc(klang_protocol::RpcError::new(
                    klang_protocol::RpcErrorCode::INVALID_REQUEST,
                    "a service lease is already active on this KlangClient connection",
                )));
            }
            *guard = Some(IncomingService {
                sender: req_tx,
                token,
            });
        }

        let registration = match self.register_service_raw(params).await {
            Ok(reg) => reg,
            Err(err) => {
                clear_incoming_service_if_token(self, token);
                return Err(err);
            }
        };

        let interval_secs = u64::from(registration.ttl_secs / 3).max(1);
        let hb_client = self.clone();
        let hb_lease_id = registration.lease_id.clone();
        let heartbeat_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if hb_client
                    .heartbeat_service(&ServiceLeaseParams {
                        lease_id: hb_lease_id.clone(),
                    })
                    .await
                    .is_err()
                {
                    clear_incoming_service_if_token(&hb_client, token);
                    break;
                }
            }
        });

        Ok(ServiceLease {
            client: self.clone(),
            registration,
            requests: req_rx,
            heartbeat_task,
            token,
            unregister_on_drop: true,
        })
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
    // Signal EOF to the server so `reader_task` unblocks and exits when all `KlangClient`
    // handles are dropped.
    drop(writer.shutdown().await);
}

async fn reader_task(
    read_half: OwnedReadHalf,
    pending: PendingMap,
    events_tx: broadcast::Sender<EventNotification>,
    events_bus: EventBus,
    incoming_requests: IncomingRequestSink,
) {
    let mut reader = BufReader::new(read_half);
    let max_read = u64::try_from(MAX_LINE_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf = Vec::new();

    loop {
        buf.clear();
        if buf.capacity() > 64 * 1024 {
            buf.shrink_to(16 * 1024);
        }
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
                        if events_tx.receiver_count() > 0
                            && let Ok(event) =
                                serde_json::from_value::<EventNotification>(notification.params)
                        {
                            drop(events_tx.send(event));
                        }
                    }
                    WireMessage::Request(request) => {
                        let tx = incoming_requests
                            .lock()
                            .ok()
                            .and_then(|guard| guard.as_ref().map(|svc| svc.sender.clone()));
                        if let Some(tx) = tx {
                            drop(tx.try_send(request));
                        }
                    }
                    WireMessage::Notification(_) => {}
                }
            }
        }
    }

    // Wake all in-flight callers, event subscribers, and service request listeners on disconnect.
    if let Ok(mut guard) = pending.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = events_bus.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = incoming_requests.lock() {
        *guard = None;
    }
    drop(events_tx);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Paused time: the 50 ms timeout and the 1 s guard elapse on the virtual clock.
    #[tokio::test(start_paused = true)]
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
            incoming_requests: Arc::new(Mutex::new(None)),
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

    #[tokio::test(start_paused = true)]
    async fn cancelled_send_request_removes_pending_entry() {
        let (outbound_tx, _outbound_rx) = mpsc::channel::<String>(1);
        outbound_tx.try_send("occupied\n".to_owned()).unwrap();

        let (events_tx, _) = broadcast::channel::<EventNotification>(1);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let client = KlangClient {
            outbound: outbound_tx,
            pending: Arc::clone(&pending),
            events: Arc::new(Mutex::new(Some(events_tx))),
            incoming_requests: Arc::new(Mutex::new(None)),
            next_id: Arc::new(AtomicI64::new(1)),
            request_timeout: Duration::from_secs(60),
            hello: HelloResult {
                protocol: PROTOCOL_VERSION.to_owned(),
                daemon_version: String::new(),
                revision: klang_protocol::Revision::default(),
                capabilities: Vec::new(),
            },
        };

        let task = tokio::spawn(async move {
            drop(client.status().await);
        });
        for _ in 0..100 {
            if pending.lock().unwrap().len() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            pending.lock().unwrap().len(),
            1,
            "request should register its pending entry before blocking"
        );
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(
            pending.lock().unwrap().is_empty(),
            "cancelled request must remove its pending entry"
        );
    }

    #[tokio::test]
    async fn dropping_service_lease_enqueues_unregister() {
        let (outbound_tx, mut outbound_rx) = mpsc::channel::<String>(4);
        let (events_tx, _) = broadcast::channel::<EventNotification>(1);
        let client = KlangClient {
            outbound: outbound_tx,
            pending: Arc::new(Mutex::new(HashMap::new())),
            events: Arc::new(Mutex::new(Some(events_tx))),
            incoming_requests: Arc::new(Mutex::new(None)),
            next_id: Arc::new(AtomicI64::new(1)),
            request_timeout: Duration::from_secs(1),
            hello: HelloResult {
                protocol: PROTOCOL_VERSION.to_owned(),
                daemon_version: String::new(),
                revision: klang_protocol::Revision::default(),
                capabilities: Vec::new(),
            },
        };
        let (_req_tx, req_rx) = mpsc::channel::<RpcRequest>(1);
        let lease = ServiceLease {
            client,
            registration: RegisteredServiceResult {
                lease_id: "lease-7".to_owned(),
                ttl_secs: 5,
                request_timeout_ms: 1_000,
                expires_at_ms: 0,
            },
            requests: req_rx,
            heartbeat_task: tokio::spawn(async {}),
            token: 1,
            unregister_on_drop: true,
        };

        drop(lease);
        let encoded = outbound_rx
            .try_recv()
            .expect("dropping a lease should enqueue services.unregister");
        let request: RpcRequest = decode_line(&encoded).unwrap();
        assert_eq!(request.method, method::SERVICES_UNREGISTER);
        let params: ServiceLeaseParams = request.parse_params().unwrap();
        assert_eq!(params.lease_id, "lease-7");
    }

    #[test]
    fn protocol_major_mismatch_is_rejected() {
        assert!(validate_protocol_version("1.0").is_ok());
        assert!(validate_protocol_version("1.9.3").is_ok());
        assert!(matches!(
            validate_protocol_version("2.0"),
            Err(ClientError::Protocol(_))
        ));
        assert!(matches!(
            validate_protocol_version("not-a-version"),
            Err(ClientError::Protocol(_))
        ));
    }
}
