//! Bidirectional JSON-RPC service broker for `klangd` (`services.*` namespace).
//!
//! External services (such as `klang-control` for MIDI/OSC or third-party Tier 1 addons) connect
//! to `control.sock` and call `services.register` to claim an RPC namespace and advertise
//! capabilities. `klangd` then proxies matching `<namespace>.*` requests over that socket with
//! bounded queues, per-call timeouts, and TTL lease expiration.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use klang_protocol::{
    ClientSource, DEFAULT_SERVICE_REQUEST_TIMEOUT_MS, DEFAULT_SERVICE_TTL_SECS, EventNotification,
    EventTopic, MAX_SERVICE_REQUEST_TIMEOUT_MS, MAX_SERVICE_TTL_SECS,
    MIN_SERVICE_REQUEST_TIMEOUT_MS, MIN_SERVICE_TTL_SECS, PublishServiceEventParams,
    RESERVED_SERVICE_NAMESPACES, RegisterServiceParams, RegisteredServiceResult, RequestId,
    Revision, RpcError, RpcErrorCode, RpcRequest, RpcResponse, ServiceHeartbeatResult, ServiceInfo,
    ServiceLeaseParams, WireMessage, methods::method,
};
use tokio::sync::{broadcast, mpsc, oneshot};
// Tokio's clock (identical to `std` in production) so lease expiry can be tested with paused time.
use tokio::time::Instant;
use tracing::{debug, info, warn};

/// Maximum concurrent in-flight proxied requests allowed per registered service.
const MAX_IN_FLIGHT_PER_SERVICE: usize = 64;

/// Interval at which the broker sweeps expired service leases.
pub(crate) const LEASE_SWEEP_INTERVAL: Duration = Duration::from_secs(1);

struct RegisteredService {
    id: String,
    lease_id: String,
    conn_id: u64,
    source: ClientSource,
    namespace: String,
    capabilities: Vec<String>,
    methods: Vec<String>,
    topics: Vec<EventTopic>,
    ttl: Duration,
    request_timeout: Duration,
    connected_at_ms: u64,
    expires_at: Instant,
    expires_at_ms: u64,
    writer_tx: mpsc::Sender<WireMessage>,
    in_flight: usize,
}

impl RegisteredService {
    fn info(&self) -> ServiceInfo {
        ServiceInfo {
            id: self.id.clone(),
            namespace: self.namespace.clone(),
            capabilities: self.capabilities.clone(),
            methods: self.methods.clone(),
            topics: self.topics.clone(),
            connected_at_ms: self.connected_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }

    fn allows_method(&self, full_method: &str) -> bool {
        self.methods.is_empty() || self.methods.iter().any(|m| m == "*" || m == full_method)
    }
}

struct PendingCall {
    namespace: String,
    reply: oneshot::Sender<RpcResponse>,
}

struct ConnectedPeer {
    pid: Option<u32>,
    client: Option<String>,
}

/// Snapshot of registered services and named clients with their OS PIDs.
pub(crate) struct PeerSnapshot {
    pub(crate) services: Vec<(String, u32)>,
    pub(crate) clients: Vec<(String, u32)>,
}

struct BrokerState {
    /// Active services keyed by namespace.
    by_namespace: BTreeMap<String, RegisteredService>,
    /// Pending proxied calls keyed by `(service_conn_id, proxy_request_id)`.
    pending: HashMap<(u64, i64), PendingCall>,
    /// Connected `control.sock` peers keyed by `conn_id` (used by `system.metrics`).
    peers: BTreeMap<u64, ConnectedPeer>,
    next_lease_seq: u64,
    next_proxy_id: i64,
}

/// Cloneable handle to `klangd`'s dynamic service registry and RPC proxy broker.
#[derive(Clone)]
pub(crate) struct ServiceBroker {
    state: Arc<Mutex<BrokerState>>,
    events_tx: broadcast::Sender<EventNotification>,
}

impl ServiceBroker {
    /// Creates a new [`ServiceBroker`] publishing lifecycle and relayed events to `events_tx`.
    pub(crate) fn new(events_tx: broadcast::Sender<EventNotification>) -> Self {
        Self {
            state: Arc::new(Mutex::new(BrokerState {
                by_namespace: BTreeMap::new(),
                pending: HashMap::new(),
                peers: BTreeMap::new(),
                next_lease_seq: 1,
                next_proxy_id: 1,
            })),
            events_tx,
        }
    }

    /// Returns `true` if `method_name` belongs to the built-in `services.*` namespace.
    pub(crate) fn handles_method(method_name: &str) -> bool {
        matches!(
            method_name,
            method::SERVICES_REGISTER
                | method::SERVICES_HEARTBEAT
                | method::SERVICES_UNREGISTER
                | method::SERVICES_LIST
                | method::SERVICES_PUBLISH_EVENT
        )
    }

    /// Handles a `services.*` RPC on connection `conn_id`.
    pub(crate) fn handle_request(
        &self,
        conn_id: u64,
        source: ClientSource,
        writer_tx: &mpsc::Sender<WireMessage>,
        req: &RpcRequest,
    ) -> RpcResponse {
        match req.method.as_str() {
            method::SERVICES_REGISTER => {
                let params: RegisterServiceParams = match req.parse_params() {
                    Ok(p) => p,
                    Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
                };
                match self.register(conn_id, source, writer_tx.clone(), params) {
                    Ok(res) => RpcResponse::from_serializable(req.id.clone(), &res),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                }
            }
            method::SERVICES_HEARTBEAT => {
                let params: ServiceLeaseParams = match req.parse_params() {
                    Ok(p) => p,
                    Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
                };
                match self.heartbeat(conn_id, &params.lease_id) {
                    Ok(res) => RpcResponse::from_serializable(req.id.clone(), &res),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                }
            }
            method::SERVICES_UNREGISTER => {
                let params: ServiceLeaseParams = match req.parse_params() {
                    Ok(p) => p,
                    Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
                };
                match self.unregister(conn_id, &params.lease_id) {
                    Ok(()) => RpcResponse::ok_null(req.id.clone()),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                }
            }
            method::SERVICES_LIST => RpcResponse::from_serializable(req.id.clone(), &self.list()),
            method::SERVICES_PUBLISH_EVENT => {
                let params: PublishServiceEventParams = match req.parse_params() {
                    Ok(p) => p,
                    Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
                };
                match self.publish_event(conn_id, params) {
                    Ok(()) => RpcResponse::ok_null(req.id.clone()),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                }
            }
            _ => RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(
                    RpcErrorCode::METHOD_NOT_FOUND,
                    format!("unknown services method {:?}", req.method),
                ),
            ),
        }
    }

    /// Lists all active (non-expired) registered services.
    pub(crate) fn list(&self) -> Vec<ServiceInfo> {
        let Ok(guard) = self.lock_state() else {
            return Vec::new();
        };
        let now = Instant::now();
        guard
            .by_namespace
            .values()
            .filter(|svc| svc.expires_at > now)
            .map(RegisteredService::info)
            .collect()
    }

    /// Returns `true` if a live (non-expired) service currently owns `namespace`.
    pub(crate) fn has_namespace(&self, namespace: &str) -> bool {
        let Ok(guard) = self.lock_state() else {
            return false;
        };
        let now = Instant::now();
        guard
            .by_namespace
            .get(namespace)
            .is_some_and(|svc| svc.expires_at > now)
    }

    /// Returns all unique capability flags advertised by currently active services.
    pub(crate) fn active_capabilities(&self) -> Vec<String> {
        let Ok(guard) = self.lock_state() else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut caps = Vec::new();
        for svc in guard.by_namespace.values().filter(|s| s.expires_at > now) {
            for cap in &svc.capabilities {
                if !caps.contains(cap) {
                    caps.push(cap.clone());
                }
            }
        }
        caps
    }

    /// Attempts to proxy `req` to a registered service owning its `<namespace>.*` prefix.
    ///
    /// Returns `None` if no registered service owns the namespace (caller should fall through to
    /// built-in dispatch).
    pub(crate) async fn proxy_if_registered(&self, req: &RpcRequest) -> Option<RpcResponse> {
        let (namespace, _) = req.method.split_once('.')?;
        let prepared = {
            let mut guard = self.lock_state().ok()?;
            let now = Instant::now();
            let svc = guard.by_namespace.get_mut(namespace)?;
            if svc.expires_at <= now {
                return None;
            }
            if !svc.allows_method(&req.method) {
                return Some(RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(
                        RpcErrorCode::METHOD_NOT_FOUND,
                        format!(
                            "service {:?} does not expose method {:?}",
                            svc.id, req.method
                        ),
                    ),
                ));
            }
            if svc.in_flight >= MAX_IN_FLIGHT_PER_SERVICE {
                return Some(RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(
                        RpcErrorCode::SERVICE_UNAVAILABLE,
                        format!("service {:?} is overloaded", svc.id),
                    ),
                ));
            }
            let conn_id = svc.conn_id;
            let service_id = svc.id.clone();
            let timeout = svc.request_timeout;
            let writer_tx = svc.writer_tx.clone();
            svc.in_flight += 1;

            let proxy_id = guard.next_proxy_id;
            guard.next_proxy_id = guard.next_proxy_id.wrapping_add(1).max(1);
            let (reply_tx, reply_rx) = oneshot::channel();
            guard.pending.insert(
                (conn_id, proxy_id),
                PendingCall {
                    namespace: namespace.to_owned(),
                    reply: reply_tx,
                },
            );
            (conn_id, service_id, proxy_id, timeout, writer_tx, reply_rx)
        };

        let (conn_id, service_id, proxy_id, timeout, writer_tx, reply_rx) = prepared;
        let forwarded = RpcRequest::with_params(proxy_id, req.method.clone(), req.params.clone());

        if writer_tx.try_send(WireMessage::Request(forwarded)).is_err() {
            self.cancel_pending(conn_id, proxy_id);
            return Some(RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(
                    RpcErrorCode::SERVICE_UNAVAILABLE,
                    format!("service {service_id:?} write queue unavailable"),
                ),
            ));
        }

        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(mut resp)) => {
                resp.id = Some(req.id.clone());
                Some(resp)
            }
            Ok(Err(_)) => Some(RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(
                    RpcErrorCode::SERVICE_UNAVAILABLE,
                    format!("service {service_id:?} disconnected before replying"),
                ),
            )),
            Err(_) => {
                self.cancel_pending(conn_id, proxy_id);
                warn!(
                    service = %service_id,
                    method = %req.method,
                    timeout_ms = timeout.as_millis(),
                    "proxied service request timed out"
                );
                Some(RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(
                        RpcErrorCode::SERVICE_TIMEOUT,
                        format!(
                            "service {service_id:?} timed out after {} ms",
                            timeout.as_millis()
                        ),
                    ),
                ))
            }
        }
    }

    /// Delivers a `WireMessage::Response` received from service connection `conn_id` to the
    /// waiting caller.
    pub(crate) fn complete_response(&self, conn_id: u64, resp: RpcResponse) {
        let Some(RequestId::Number(proxy_id)) = resp.id else {
            debug!(conn_id, "ignoring service response with non-numeric id");
            return;
        };
        let Ok(mut guard) = self.lock_state() else {
            return;
        };
        let Some(pending) = guard.pending.remove(&(conn_id, proxy_id)) else {
            debug!(
                conn_id,
                proxy_id, "ignoring late or unknown service response"
            );
            return;
        };
        if let Some(svc) = guard.by_namespace.get_mut(&pending.namespace) {
            svc.in_flight = svc.in_flight.saturating_sub(1);
        }
        drop(pending.reply.send(resp));
    }

    /// Records a newly accepted `control.sock` connection and its peer PID (from `SO_PEERCRED`).
    pub(crate) fn connect(&self, conn_id: u64, pid: Option<u32>) {
        let Ok(mut guard) = self.lock_state() else {
            return;
        };
        guard
            .peers
            .insert(conn_id, ConnectedPeer { pid, client: None });
    }

    /// Associates a client name from `system.hello` with connection `conn_id`.
    pub(crate) fn set_client_name(&self, conn_id: u64, client: &str) {
        let Ok(mut guard) = self.lock_state() else {
            return;
        };
        if let Some(peer) = guard.peers.get_mut(&conn_id) {
            peer.client = Some(client.to_owned());
        }
    }

    /// Returns registered services and named clients with their OS PIDs for `system.metrics`.
    pub(crate) fn snapshot_peers(&self) -> PeerSnapshot {
        let Ok(guard) = self.lock_state() else {
            return PeerSnapshot {
                services: Vec::new(),
                clients: Vec::new(),
            };
        };
        let now = Instant::now();
        let services = guard
            .by_namespace
            .values()
            .filter(|svc| svc.expires_at > now)
            .filter_map(|svc| {
                let pid = guard.peers.get(&svc.conn_id)?.pid?;
                Some((svc.id.clone(), pid))
            })
            .collect();
        let clients = guard
            .peers
            .values()
            .filter_map(|peer| Some((peer.client.clone()?, peer.pid?)))
            .collect();
        PeerSnapshot { services, clients }
    }

    /// Cleans up all services and in-flight calls bound to `conn_id` when its socket closes.
    pub(crate) fn disconnect(&self, conn_id: u64) {
        let removed: Vec<(String, String)> = {
            let Ok(mut guard) = self.lock_state() else {
                return;
            };
            let namespaces: Vec<String> = guard
                .by_namespace
                .iter()
                .filter(|(_, svc)| svc.conn_id == conn_id)
                .map(|(ns, _)| ns.clone())
                .collect();
            let mut out = Vec::with_capacity(namespaces.len());
            for ns in namespaces {
                if let Some(svc) = guard.by_namespace.remove(&ns) {
                    out.push((svc.id, svc.namespace));
                }
            }
            guard.pending.retain(|(cid, _), _| *cid != conn_id);
            guard.peers.remove(&conn_id);
            out
        };

        for (id, namespace) in removed {
            info!(service = %id, %namespace, "service disconnected; namespace released");
            self.emit_service_event("disconnected", &id, &namespace);
        }
    }

    /// Evicts any services whose TTL lease has elapsed without a heartbeat.
    pub(crate) fn sweep_expired(&self) {
        let now = Instant::now();
        let expired: Vec<(String, String, u64)> = {
            let Ok(mut guard) = self.lock_state() else {
                return;
            };
            let namespaces: Vec<String> = guard
                .by_namespace
                .iter()
                .filter(|(_, svc)| svc.expires_at <= now)
                .map(|(ns, _)| ns.clone())
                .collect();
            let mut out = Vec::with_capacity(namespaces.len());
            for ns in namespaces {
                if let Some(svc) = guard.by_namespace.remove(&ns) {
                    out.push((svc.id, svc.namespace, svc.conn_id));
                }
            }
            for (_, ns, cid) in &out {
                guard
                    .pending
                    .retain(|(p_cid, _), call| *p_cid != *cid || call.namespace != *ns);
            }
            out
        };

        for (id, namespace, _) in expired {
            warn!(service = %id, %namespace, "service lease expired; namespace evicted");
            self.emit_service_event("expired", &id, &namespace);
        }
    }

    fn register(
        &self,
        conn_id: u64,
        source: ClientSource,
        writer_tx: mpsc::Sender<WireMessage>,
        params: RegisterServiceParams,
    ) -> Result<RegisteredServiceResult, RpcError> {
        let (ttl_secs, request_timeout_ms) = validate_register_params(&params)?;

        let ttl = Duration::from_secs(u64::from(ttl_secs));
        let request_timeout = Duration::from_millis(u64::from(request_timeout_ms));
        let now = Instant::now();
        let connected_at_ms = now_epoch_ms();
        let expires_at_ms = connected_at_ms.saturating_add(u64::from(ttl_secs) * 1000);

        let result = {
            let mut guard = self.lock_state()?;
            if let Some(existing) = guard.by_namespace.get(&params.namespace) {
                if existing.expires_at > now {
                    return Err(RpcError::new(
                        RpcErrorCode::NAMESPACE_CONFLICT,
                        format!(
                            "namespace {:?} is already registered by {:?}",
                            params.namespace, existing.id
                        ),
                    ));
                }
                let stale_conn = existing.conn_id;
                let stale_ns = existing.namespace.clone();
                guard
                    .pending
                    .retain(|(cid, _), call| *cid != stale_conn || call.namespace != stale_ns);
            }
            let lease_id = format!("lease-{}", guard.next_lease_seq);
            guard.next_lease_seq = guard.next_lease_seq.saturating_add(1);
            guard.by_namespace.insert(
                params.namespace.clone(),
                RegisteredService {
                    id: params.id.clone(),
                    lease_id: lease_id.clone(),
                    conn_id,
                    source,
                    namespace: params.namespace.clone(),
                    capabilities: params.capabilities,
                    methods: params.methods,
                    topics: params.topics,
                    ttl,
                    request_timeout,
                    connected_at_ms,
                    expires_at: now + ttl,
                    expires_at_ms,
                    writer_tx,
                    in_flight: 0,
                },
            );
            RegisteredServiceResult {
                lease_id,
                ttl_secs,
                request_timeout_ms,
                expires_at_ms,
            }
        };

        info!(
            service = %params.id,
            namespace = %params.namespace,
            ttl_secs,
            "registered external service"
        );
        self.emit_service_event("registered", &params.id, &params.namespace);
        Ok(result)
    }

    fn heartbeat(&self, conn_id: u64, lease_id: &str) -> Result<ServiceHeartbeatResult, RpcError> {
        let mut guard = self.lock_state()?;
        let now = Instant::now();
        let Some(svc) = guard
            .by_namespace
            .values_mut()
            .find(|s| s.lease_id == lease_id && s.conn_id == conn_id && s.expires_at > now)
        else {
            return Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("unknown, expired, or unowned service lease {lease_id:?}"),
            ));
        };
        let ttl_ms = u64::try_from(svc.ttl.as_millis()).unwrap_or(u64::MAX);
        svc.expires_at = now + svc.ttl;
        svc.expires_at_ms = now_epoch_ms().saturating_add(ttl_ms);
        Ok(ServiceHeartbeatResult {
            lease_id: lease_id.to_owned(),
            expires_at_ms: svc.expires_at_ms,
        })
    }

    fn unregister(&self, conn_id: u64, lease_id: &str) -> Result<(), RpcError> {
        let removed = {
            let mut guard = self.lock_state()?;
            let ns = guard
                .by_namespace
                .iter()
                .find_map(|(ns, s)| {
                    (s.lease_id == lease_id && s.conn_id == conn_id).then(|| ns.clone())
                })
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NOT_FOUND,
                        format!("unknown or unowned service lease {lease_id:?}"),
                    )
                })?;
            let svc = guard.by_namespace.remove(&ns);
            guard
                .pending
                .retain(|(cid, _), call| *cid != conn_id || call.namespace != ns);
            svc.map(|s| (s.id, s.namespace))
        };

        if let Some((id, namespace)) = removed {
            info!(service = %id, %namespace, "service unregistered cleanly");
            self.emit_service_event("unregistered", &id, &namespace);
        }
        Ok(())
    }

    fn publish_event(
        &self,
        conn_id: u64,
        params: PublishServiceEventParams,
    ) -> Result<(), RpcError> {
        let source = {
            let guard = self.lock_state()?;
            let now = Instant::now();
            let Some(svc) = guard.by_namespace.values().find(|s| {
                s.lease_id == params.lease_id && s.conn_id == conn_id && s.expires_at > now
            }) else {
                return Err(RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!(
                        "unknown, expired, or unowned service lease {:?}",
                        params.lease_id
                    ),
                ));
            };
            if !svc.topics.contains(&params.topic) {
                return Err(RpcError::new(
                    RpcErrorCode::INVALID_PARAMS,
                    format!(
                        "service {:?} did not declare topic {:?}",
                        svc.id, params.topic
                    ),
                ));
            }
            svc.source
        };

        drop(self.events_tx.send(EventNotification {
            revision: Revision(0),
            topic: params.topic,
            source,
            payload: params.payload,
        }));
        Ok(())
    }

    fn cancel_pending(&self, conn_id: u64, proxy_id: i64) {
        let Ok(mut guard) = self.lock_state() else {
            return;
        };
        if let Some(pending) = guard.pending.remove(&(conn_id, proxy_id))
            && let Some(svc) = guard.by_namespace.get_mut(&pending.namespace)
        {
            svc.in_flight = svc.in_flight.saturating_sub(1);
        }
    }

    fn emit_service_event(&self, action: &str, id: &str, namespace: &str) {
        drop(self.events_tx.send(EventNotification {
            revision: Revision(0),
            topic: EventTopic::Services,
            source: ClientSource::Internal,
            payload: serde_json::json!({
                "action": action,
                "id": id,
                "namespace": namespace,
            }),
        }));
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, BrokerState>, RpcError> {
        self.state.lock().map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("service broker lock poisoned: {err}"),
            )
        })
    }
}

fn validate_register_params(params: &RegisterServiceParams) -> Result<(u32, u32), RpcError> {
    validate_slug("id", &params.id)?;
    validate_slug("namespace", &params.namespace)?;
    if RESERVED_SERVICE_NAMESPACES.contains(&params.namespace.as_str()) {
        return Err(RpcError::new(
            RpcErrorCode::NAMESPACE_CONFLICT,
            format!("namespace {:?} is reserved by klangd", params.namespace),
        ));
    }

    let ttl_secs = params.ttl_secs.unwrap_or(DEFAULT_SERVICE_TTL_SECS);
    if !(MIN_SERVICE_TTL_SECS..=MAX_SERVICE_TTL_SECS).contains(&ttl_secs) {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!(
                "ttl_secs must be in {MIN_SERVICE_TTL_SECS}..={MAX_SERVICE_TTL_SECS}, got {ttl_secs}"
            ),
        ));
    }
    let request_timeout_ms = params
        .request_timeout_ms
        .unwrap_or(DEFAULT_SERVICE_REQUEST_TIMEOUT_MS);
    if !(MIN_SERVICE_REQUEST_TIMEOUT_MS..=MAX_SERVICE_REQUEST_TIMEOUT_MS)
        .contains(&request_timeout_ms)
    {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!(
                "request_timeout_ms must be in {MIN_SERVICE_REQUEST_TIMEOUT_MS}..={MAX_SERVICE_REQUEST_TIMEOUT_MS}, got {request_timeout_ms}"
            ),
        ));
    }
    let prefix = format!("{}.", params.namespace);
    for m in &params.methods {
        if m != "*" && !m.starts_with(&prefix) {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("method {m:?} must be \"*\" or start with {prefix:?}"),
            ));
        }
    }
    if params.topics.contains(&EventTopic::Services) {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            "EventTopic::Services is reserved for klangd lifecycle notifications",
        ));
    }
    Ok((ttl_secs, request_timeout_ms))
}

fn validate_slug(field: &str, value: &str) -> Result<(), RpcError> {
    let valid = !value.is_empty()
        && value.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !valid {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("{field} {value:?} must be a lowercase slug ([a-z][a-z0-9_-]*)"),
        ));
    }
    Ok(())
}

fn now_epoch_ms() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
}
#[cfg(test)]
mod lease_tests {
    use super::*;

    fn params(ttl_secs: u32) -> RegisterServiceParams {
        RegisterServiceParams {
            id: "midi-test".to_owned(),
            namespace: "midi".to_owned(),
            capabilities: Vec::new(),
            methods: Vec::new(),
            topics: Vec::new(),
            ttl_secs: Some(ttl_secs),
            request_timeout_ms: None,
        }
    }

    // Paused time: `advance` moves the clock instantly, so a 5 s minimum TTL costs no wall time
    // and the test cannot flake on a slow machine.
    #[tokio::test(start_paused = true)]
    async fn leases_expire_without_heartbeats_and_heartbeats_extend_them() {
        let (events_tx, mut events_rx) = broadcast::channel(16);
        let broker = ServiceBroker::new(events_tx);
        let (writer_tx, _writer_rx) = mpsc::channel(8);
        let lease = broker
            .register(7, ClientSource::Script, writer_tx, params(5))
            .unwrap()
            .lease_id;
        assert!(broker.has_namespace("midi"));

        // A heartbeat before expiry extends the lease past the original deadline.
        tokio::time::advance(Duration::from_secs(4)).await;
        broker.heartbeat(7, &lease).unwrap();
        tokio::time::advance(Duration::from_secs(4)).await;
        broker.sweep_expired();
        assert!(
            broker.has_namespace("midi"),
            "heartbeat must extend the lease"
        );

        // Another connection cannot heartbeat someone else's lease.
        assert!(broker.heartbeat(8, &lease).is_err());

        // Silence past the TTL: the sweep evicts it and announces why.
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(
            !broker.has_namespace("midi"),
            "expired leases are inactive before the sweep"
        );
        broker.sweep_expired();
        assert_eq!(broker.list(), []);
        assert!(
            broker.heartbeat(7, &lease).is_err(),
            "expired leases cannot be revived"
        );

        let actions: Vec<String> = std::iter::from_fn(|| events_rx.try_recv().ok())
            .filter_map(|e| e.payload["action"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(actions, ["registered", "expired"]);

        // The namespace is free again.
        let (new_writer_tx, _new_writer_rx) = mpsc::channel(8);
        assert!(
            broker
                .register(9, ClientSource::Script, new_writer_tx, params(5))
                .is_ok()
        );
    }
}
