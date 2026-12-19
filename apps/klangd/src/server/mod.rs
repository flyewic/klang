//! Tokio NDJSON JSON-RPC 2.0 Unix-domain socket server for `klangd`.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::{
    DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use klang_dsp::ExternalPluginHost;
use klang_protocol::{
    AudioStatus, ClientSource, EventNotification, EventTopic, HelloParams, HelloResult,
    MAX_LINE_BYTES, RestartMode, RestartResult, Revision, RpcError, RpcErrorCode, RpcNotification,
    RpcOutcome, RpcRequest, RpcResponse, SubscribeParams, WireMessage, encode_line,
    methods::method,
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use crate::broker::{LEASE_SWEEP_INTERVAL, ServiceBroker};
use crate::engine_actor::EngineHandle;
use crate::lifecycle::Lifecycle;
use crate::plugins::PluginSupervisor;
use crate::scripts::ScriptHost;

pub(crate) const EVENT_BROADCAST_CAPACITY: usize = 256;
const CONNECTION_WRITER_CAPACITY: usize = 64;
const MAX_CONTROL_CONNECTIONS: usize = 128;
const MAX_CONCURRENT_BLOCKING_RPCS: usize = 32;
const CONNECTION_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_HELLO_CLIENT_NAME_BYTES: usize = 128;
const MAX_HELLO_PROTOCOL_BYTES: usize = 64;
static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
static BLOCKING_RPC_LIMIT: Semaphore = Semaphore::const_new(MAX_CONCURRENT_BLOCKING_RPCS);

#[derive(Clone)]
pub(crate) struct ConnectionCtx {
    pub(crate) engine: EngineHandle,
    pub(crate) plugins: PluginSupervisor,
    pub(crate) scripts: ScriptHost,
    pub(crate) broker: ServiceBroker,
    pub(crate) dsp_host: Arc<dyn ExternalPluginHost>,
    pub(crate) events_tx: broadcast::Sender<EventNotification>,
    pub(crate) lifecycle: Lifecycle,
}

/// Binds `control.sock` and serves clients until `shutdown_rx` resolves.
///
/// Ensures the parent directory exists as a private `0700` directory owned by the current user
/// (creating missing components with `0700`, refusing non-private existing parents), refuses
/// startup if another `klangd` is already listening, removes stale socket files before binding,
/// calls [`KlangEngine::shutdown`] on exit, and unlinks the socket.
pub(crate) async fn serve_control_socket(
    socket_path: &Path,
    ctx: ConnectionCtx,
    mut shutdown_rx: oneshot::Receiver<()>,
) -> Result<()> {
    prepare_socket_dir(socket_path)?;
    ensure_socket_path_available(socket_path).await?;
    let daemon_uid = current_uid()?;
    ctx.lifecycle.set_resume_path(resume_path_for(socket_path));

    let connection_permits = Arc::new(Semaphore::new(MAX_CONTROL_CONNECTIONS));
    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding control socket at {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("setting 0600 permissions on {}", socket_path.display()))?;
    info!(path = %socket_path.display(), "klangd control socket listening");

    // Spawn off-RT Luau script event dispatcher subscribed to daemon events.
    let mut script_events_rx = ctx.events_tx.subscribe();
    let script_engine = ctx.engine.clone();
    let script_host = ctx.scripts.clone();
    let script_events_tx = ctx.events_tx.clone();
    let script_task = tokio::spawn(async move {
        loop {
            match script_events_rx.recv().await {
                Ok(evt) => {
                    script_host
                        .dispatch_event(&evt, &script_engine, &script_events_tx)
                        .await;
                }
                Err(RecvError::Lagged(skipped)) => {
                    warn!(skipped, "Luau script event dispatcher lagged");
                }
                Err(RecvError::Closed) => break,
            }
        }
    });

    let sweep_broker = ctx.broker.clone();
    let sweep_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(LEASE_SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            sweep_broker.sweep_expired();
        }
    });

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                info!("klangd shutting down");
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        let Ok(permit) = Arc::clone(&connection_permits).try_acquire_owned() else {
                            warn!(
                                max = MAX_CONTROL_CONNECTIONS,
                                "rejecting control client: connection cap reached"
                            );
                            drop(stream);
                            continue;
                        };
                        let conn_ctx = ctx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_connection(stream, conn_ctx, daemon_uid).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to accept client connection");
                    }
                }
            }
        }
    }

    sweep_task.abort();
    script_task.abort();
    if ctx.lifecycle.requested_restart().is_some() {
        // Rewrite the hand-over with the very latest state; the copy written when the restart
        // was accepted stays in place if this fails.
        if let Err(err) = write_resume_state(&ctx).await {
            warn!(error = %err.message, "could not refresh restart hand-over; using the earlier copy");
        }
    }
    ctx.plugins.shutdown_all().await;
    ctx.engine.shutdown().await;
    if socket_path.exists() {
        drop(fs::remove_file(socket_path));
    }
    Ok(())
}

pub(crate) fn prepare_socket_dir(socket_path: &Path) -> Result<()> {
    let parent = socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);

    validate_xdg_runtime_dir_if_used(&parent)?;
    let exists = match fs::symlink_metadata(&parent) {
        Ok(_) => true,
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => {
            return Err(err)
                .with_context(|| format!("inspecting runtime dir {}", parent.display()));
        }
    };
    if !exists {
        create_private_dir_all(&parent)?;
    }
    verify_owned_directory(&parent)
}

fn create_private_dir_all(dir: &Path) -> Result<()> {
    let mut missing = Vec::new();
    let mut current = dir;
    loop {
        match fs::symlink_metadata(current) {
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(current.to_path_buf());
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("inspecting runtime dir {}", current.display()));
            }
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current || parent.as_os_str().is_empty() {
            break;
        }
        current = parent;
    }
    for path in missing.into_iter().rev() {
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("creating runtime dir {}", path.display()));
            }
        }
    }
    Ok(())
}

fn validate_xdg_runtime_dir_if_used(parent: &Path) -> Result<()> {
    let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let xdg_dir = PathBuf::from(xdg);
    if parent != xdg_dir.join("klang") {
        return Ok(());
    }
    if !xdg_dir.is_absolute() {
        bail!("refusing relative XDG_RUNTIME_DIR {}", xdg_dir.display());
    }
    verify_owned_directory(&xdg_dir)
        .with_context(|| format!("refusing insecure XDG_RUNTIME_DIR {}", xdg_dir.display()))
}

/// Ensures the runtime directory is a real directory owned by the current user (not a symlink
/// or another user's directory, preventing `/tmp/klang-$USER-$UID` pre-creation hijacking) and
/// that it is not accessible by group or other users.
fn verify_owned_directory(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)
        .with_context(|| format!("inspecting runtime dir {}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        bail!(
            "refusing to use non-directory or symlink runtime path {}",
            dir.display()
        );
    }
    let daemon_uid = current_uid()?;
    if meta.uid() != daemon_uid {
        bail!(
            "runtime dir {} is owned by uid {}, expected uid {}",
            dir.display(),
            meta.uid(),
            daemon_uid
        );
    }
    if meta.mode() & 0o077 != 0 {
        bail!(
            "runtime dir {} has group/other permissions (mode {:o}); expected 0700",
            dir.display(),
            meta.mode() & 0o777
        );
    }
    Ok(())
}

fn current_uid() -> Result<u32> {
    Ok(fs::metadata("/proc/self")
        .context("reading /proc/self to determine daemon UID")?
        .uid())
}

pub(crate) async fn ensure_socket_path_available(socket_path: &Path) -> Result<()> {
    let daemon_uid = current_uid()?;
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("inspecting existing path {}", socket_path.display()));
        }
    };

    if !meta.file_type().is_socket() {
        bail!(
            "refusing to remove non-socket path at {}",
            socket_path.display()
        );
    }
    if meta.uid() != daemon_uid {
        bail!(
            "refusing to touch socket at {} owned by uid {} (expected uid {})",
            socket_path.display(),
            meta.uid(),
            daemon_uid
        );
    }
    let expected_dev = meta.dev();
    let expected_ino = meta.ino();

    match tokio::time::timeout(SOCKET_PROBE_TIMEOUT, UnixStream::connect(socket_path)).await {
        Ok(Ok(_stream)) => {
            bail!(
                "another klangd instance is already listening at {}",
                socket_path.display()
            );
        }
        // Only ConnectionRefused proves no live listener is bound to the socket path.
        // Treat ConnectionReset/ConnectionAborted as probe errors to avoid unlinking a live daemon.
        Ok(Err(err)) if err.kind() == io::ErrorKind::ConnectionRefused => {
            recheck_removable_socket(socket_path, daemon_uid, expected_dev, expected_ino)?;
            match fs::remove_file(socket_path) {
                Ok(()) => Ok(()),
                Err(rm_err) if rm_err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(rm_err) => Err(rm_err)
                    .with_context(|| format!("removing stale socket at {}", socket_path.display())),
            }
        }
        Ok(Err(err)) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(Err(err)) => Err(err)
            .with_context(|| format!("probing existing socket at {}", socket_path.display())),
        Err(_elapsed) => bail!(
            "timed out probing existing socket at {}; refusing to remove it",
            socket_path.display()
        ),
    }
}

fn recheck_removable_socket(
    socket_path: &Path,
    daemon_uid: u32,
    expected_dev: u64,
    expected_ino: u64,
) -> Result<()> {
    match fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket()
                || meta.uid() != daemon_uid
                || meta.dev() != expected_dev
                || meta.ino() != expected_ino
            {
                bail!(
                    "socket path {} changed while probing; refusing to remove it",
                    socket_path.display()
                );
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            Err(err).with_context(|| format!("re-inspecting socket at {}", socket_path.display()))
        }
    }
}

fn peer_pid(stream: &UnixStream) -> Option<u32> {
    stream
        .peer_cred()
        .ok()
        .and_then(|c| c.pid())
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&p| p > 0)
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    remaining: u64,
    buf: &mut Vec<u8>,
    idle_timeout: Option<Duration>,
) -> std::result::Result<io::Result<usize>, tokio::time::error::Elapsed> {
    let mut bounded = reader.take(remaining);
    match idle_timeout {
        Some(limit) => tokio::time::timeout(limit, bounded.read_until(b'\n', buf)).await,
        None => Ok(bounded.read_until(b'\n', buf).await),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "connection loop multiplexes reads, writes, events, and restart hand-off"
)]
async fn handle_connection(stream: UnixStream, ctx: ConnectionCtx, daemon_uid: u32) {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    if !stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == daemon_uid)
    {
        warn!(conn_id, "rejecting control client with mismatched peer UID");
        return;
    }
    ctx.broker.connect(conn_id, peer_pid(&stream));
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let (writer_tx, flushed_rx, writer_task) = spawn_connection_writer(write_half);

    let mut events_rx: Option<broadcast::Receiver<EventNotification>> = None;
    let mut subscribed: HashSet<EventTopic> = HashSet::new();
    let mut client_source = ClientSource::Script;

    let max_frame_bytes = MAX_LINE_BYTES.saturating_add(1);
    let mut buf = Vec::new();

    loop {
        if buf.len() > MAX_LINE_BYTES {
            let resp = RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::INVALID_REQUEST, "message exceeds 4 MiB limit"),
            );
            drop(writer_tx.send(WireMessage::Response(resp)).await);
            break;
        }

        let remaining =
            u64::try_from(max_frame_bytes.saturating_sub(buf.len())).unwrap_or(u64::MAX);
        // Passive event subscribers (e.g. `klang watch`, idle GUI) legitimately send no requests
        // for long periods; only apply the idle timeout when no event subscription is active.
        let idle_timeout = subscribed.is_empty().then_some(CONNECTION_IDLE_TIMEOUT);
        tokio::select! {
            read_res = read_bounded_line(&mut reader, remaining, &mut buf, idle_timeout) => {
                match read_res {
                    Ok(Ok(0)) => break,
                    Ok(Err(err)) => {
                        debug!(error = %err, "client socket read error");
                        break;
                    }
                    Err(_elapsed) => {
                        debug!(conn_id, "closing idle control client");
                        break;
                    }
                    Ok(Ok(_)) => {
                        if buf.len() > MAX_LINE_BYTES {
                            let resp = RpcResponse::err(
                                None,
                                RpcError::new(RpcErrorCode::INVALID_REQUEST, "message exceeds 4 MiB limit"),
                            );
                            drop(writer_tx.send(WireMessage::Response(resp)).await);
                            break;
                        }

                        let action = handle_incoming_line(
                            &buf,
                            conn_id,
                            &writer_tx,
                            &ctx,
                            &mut client_source,
                            &mut subscribed,
                        )
                        .await;
                        reset_line_buf(&mut buf);
                        sync_event_subscription(&mut events_rx, &subscribed, &ctx.events_tx);
                        match action {
                            LineAction::None => {}
                            LineAction::Respond(response) => {
                                if writer_tx.send(WireMessage::Response(response)).await.is_err() {
                                    break;
                                }
                            }
                            LineAction::RespondAndRestart(response) => {
                                let before = *flushed_rx.borrow();
                                if writer_tx.send(WireMessage::Response(response)).await.is_err() {
                                    ctx.lifecycle.request_restart();
                                    break;
                                }
                                schedule_restart_after_flush(
                                    flushed_rx.clone(),
                                    before,
                                    ctx.lifecycle.clone(),
                                );
                            }
                        }
                    }
                }
            }
            event_res = recv_subscribed_event(&mut events_rx), if events_rx.is_some() => {
                match event_res {
                    Ok(event) if subscribed.contains(&event.topic) => {
                        if !event_fits_wire_limit(&event) {
                            warn!(
                                topic = ?event.topic,
                                "dropping oversized event notification before write"
                            );
                        } else if let Ok(notif) =
                            RpcNotification::new(method::EVENTS_NOTIFY, &event)
                            && writer_tx.send(WireMessage::Notification(notif)).await.is_err()
                        {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(skipped)) => {
                        if !subscribed.is_empty() {
                            warn!(skipped, "event subscriber lagged behind; closing connection");
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        }
    }

    ctx.broker.disconnect(conn_id);
    drop(writer_tx);
    drop(writer_task.await);
}

fn reset_line_buf(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > 64 * 1024 {
        buf.shrink_to(8 * 1024);
    }
}

/// Returns `true` when an event notification fits in a single wire frame.
pub(crate) fn event_fits_wire_limit(event: &EventNotification) -> bool {
    RpcNotification::new(method::EVENTS_NOTIFY, event)
        .ok()
        .and_then(|notif| encode_line(&notif).ok())
        .is_some()
}

/// Broadcasts an event only if it fits in a single wire frame, so an oversized event cannot
/// terminate subscriber writers.
pub(crate) fn send_event_bounded(
    events_tx: &broadcast::Sender<EventNotification>,
    event: EventNotification,
) {
    if !event_fits_wire_limit(&event) {
        warn!(
            topic = ?event.topic,
            "dropping oversized event notification before broadcast"
        );
        return;
    }
    drop(events_tx.send(event));
}

async fn spawn_blocking_limited<F, T>(f: F) -> Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permit = BLOCKING_RPC_LIMIT
        .acquire()
        .await
        .map_err(|_err| anyhow!("blocking RPC pool is closed"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|err| anyhow!("blocking RPC task failed: {err}"))
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let end = value.floor_char_boundary(max_bytes);
    value.get(..end).unwrap_or("")
}

fn sync_event_subscription(
    events_rx: &mut Option<broadcast::Receiver<EventNotification>>,
    subscribed: &HashSet<EventTopic>,
    events_tx: &broadcast::Sender<EventNotification>,
) {
    if subscribed.is_empty() {
        *events_rx = None;
    } else if events_rx.is_none() {
        *events_rx = Some(events_tx.subscribe());
    }
}

async fn recv_subscribed_event(
    events_rx: &mut Option<broadcast::Receiver<EventNotification>>,
) -> Result<EventNotification, RecvError> {
    match events_rx.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn spawn_connection_writer(
    mut write_half: tokio::net::unix::OwnedWriteHalf,
) -> (
    mpsc::Sender<WireMessage>,
    watch::Receiver<u64>,
    tokio::task::JoinHandle<()>,
) {
    let (writer_tx, mut writer_rx) = mpsc::channel::<WireMessage>(CONNECTION_WRITER_CAPACITY);
    let (flushed_tx, flushed_rx) = watch::channel(0_u64);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = writer_rx.recv().await {
            let write_res = tokio::time::timeout(CONNECTION_WRITE_TIMEOUT, async {
                match &msg {
                    WireMessage::Response(resp) => write_response_line(&mut write_half, resp).await,
                    WireMessage::Request(req) => write_json_line(&mut write_half, req).await,
                    WireMessage::Notification(notif) => {
                        write_json_line(&mut write_half, notif).await
                    }
                }
            })
            .await;
            if !matches!(write_res, Ok(Ok(()))) {
                debug!("closing control client after write failure or timeout");
                break;
            }
            flushed_tx.send_modify(|n| *n = n.saturating_add(1));
        }
    });
    (writer_tx, flushed_rx, writer_task)
}

fn schedule_restart_after_flush(
    mut flushed_rx: watch::Receiver<u64>,
    before: u64,
    lifecycle: Lifecycle,
) {
    tokio::spawn(async move {
        drop(
            tokio::time::timeout(Duration::from_secs(1), flushed_rx.wait_for(|&n| n > before))
                .await,
        );
        lifecycle.request_restart();
    });
}

enum LineAction {
    None,
    Respond(RpcResponse),
    /// Send the response and trigger daemon shutdown once the writer task has flushed it.
    RespondAndRestart(RpcResponse),
}

async fn handle_incoming_line(
    buf: &[u8],
    conn_id: u64,
    writer_tx: &mpsc::Sender<WireMessage>,
    ctx: &ConnectionCtx,
    client_source: &mut ClientSource,
    subscribed: &mut HashSet<EventTopic>,
) -> LineAction {
    let Ok(line) = std::str::from_utf8(buf) else {
        return LineAction::Respond(RpcResponse::err(
            None,
            RpcError::new(RpcErrorCode::PARSE_ERROR, "invalid UTF-8"),
        ));
    };
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let raw_json: Value = match serde_json::from_str(trimmed) {
        Ok(val) => val,
        Err(err) => {
            return LineAction::Respond(RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::PARSE_ERROR, err.to_string()),
            ));
        }
    };

    // If this connection is a registered service replying to a proxied request, deliver the
    // response immediately without blocking the reader loop.
    if raw_json.get("method").is_none()
        && (raw_json.get("result").is_some() || raw_json.get("error").is_some())
    {
        return handle_service_response(raw_json, conn_id, &ctx.broker);
    }

    let req: RpcRequest = match serde_json::from_value(raw_json) {
        Ok(req) => req,
        Err(err) => {
            return LineAction::Respond(RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
            ));
        }
    };
    if let Err(err) = req.validate() {
        return LineAction::Respond(RpcResponse::err(
            Some(req.id),
            RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
        ));
    }

    if ServiceBroker::handles_method(&req.method) {
        return LineAction::Respond(ctx.broker.handle_request(
            conn_id,
            *client_source,
            writer_tx,
            &req,
        ));
    }

    // Spawn proxied service calls so neither the caller nor a re-entrant service stalls this
    // connection's reader loop.
    if is_proxied_namespace(&req.method, &ctx.broker) {
        let broker = ctx.broker.clone();
        let reply_tx = writer_tx.clone();
        let req_id = req.id.clone();
        tokio::spawn(async move {
            let resp = broker.proxy_if_registered(req).await.unwrap_or_else(|| {
                RpcResponse::err(
                    Some(req_id),
                    RpcError::new(
                        RpcErrorCode::SERVICE_UNAVAILABLE,
                        "registered service disconnected before dispatch",
                    ),
                )
            });
            drop(reply_tx.send(WireMessage::Response(resp)).await);
        });
        return LineAction::None;
    }

    if req.method == method::SYSTEM_RESTART {
        return handle_restart(req.id, ctx, *client_source).await;
    }

    LineAction::Respond(
        dispatch_builtin_request(req, conn_id, ctx, client_source, subscribed).await,
    )
}

fn handle_service_response(raw_json: Value, conn_id: u64, broker: &ServiceBroker) -> LineAction {
    let resp: RpcResponse = match serde_json::from_value(raw_json) {
        Ok(resp) => resp,
        Err(err) => {
            return LineAction::Respond(RpcResponse::err(
                None,
                RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
            ));
        }
    };
    if let Err(err) = resp.validate() {
        return LineAction::Respond(RpcResponse::err(
            None,
            RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
        ));
    }
    broker.complete_response(conn_id, resp);
    LineAction::None
}

fn is_proxied_namespace(method_name: &str, broker: &ServiceBroker) -> bool {
    let Some((ns, _)) = method_name.split_once('.') else {
        return false;
    };
    broker.has_namespace(ns)
}

#[cfg(test)]
async fn process_line(
    buf: &[u8],
    ctx: &ConnectionCtx,
    client_source: &mut ClientSource,
    subscribed: &mut HashSet<EventTopic>,
) -> RpcResponse {
    let (writer_tx, _writer_rx) = mpsc::channel(4);
    match handle_incoming_line(buf, 0, &writer_tx, ctx, client_source, subscribed).await {
        LineAction::Respond(resp) | LineAction::RespondAndRestart(resp) => resp,
        LineAction::None => RpcResponse::ok_null(0_i64),
    }
}

async fn dispatch_builtin_request(
    req: RpcRequest,
    conn_id: u64,
    ctx: &ConnectionCtx,
    client_source: &mut ClientSource,
    subscribed: &mut HashSet<EventTopic>,
) -> RpcResponse {
    // Handle connection-local subscription methods directly.
    match req.method.as_str() {
        method::EVENTS_SUBSCRIBE => {
            return handle_subscription(&req, subscribed, SubscriptionOp::Subscribe);
        }
        method::EVENTS_UNSUBSCRIBE => {
            return handle_subscription(&req, subscribed, SubscriptionOp::Unsubscribe);
        }
        method::SYSTEM_HELLO => {
            let hello: HelloParams = match req.parse_params() {
                Ok(hello) => hello,
                Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
            };
            if matches!(hello.source, ClientSource::Internal) {
                return RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(
                        RpcErrorCode::INVALID_PARAMS,
                        "system.hello source \"internal\" is reserved for daemon-internal events",
                    ),
                );
            }
            if hello.protocol.len() > MAX_HELLO_PROTOCOL_BYTES {
                return RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(
                        RpcErrorCode::INVALID_PARAMS,
                        format!("system.hello protocol exceeds {MAX_HELLO_PROTOCOL_BYTES} bytes"),
                    ),
                );
            }
            let client_name = truncate_utf8_bytes(&hello.client, MAX_HELLO_CLIENT_NAME_BYTES);
            *client_source = hello.source;
            ctx.broker.set_client_name(conn_id, client_name);
            let mut outcome = ctx.engine.handle_request(*client_source, req).await;
            if let RpcOutcome::Result(ref mut val) = outcome.response.outcome
                && let Ok(mut hello_res) = serde_json::from_value::<HelloResult>(val.clone())
            {
                for cap in ctx.broker.active_capabilities() {
                    if !hello_res.capabilities.contains(&cap) {
                        hello_res.capabilities.push(cap);
                    }
                }
                if let Ok(updated) = serde_json::to_value(hello_res) {
                    *val = updated;
                }
            }
            return outcome.response;
        }
        method::SYSTEM_INFO => {
            return RpcResponse::from_serializable(req.id, &ctx.lifecycle.daemon_info());
        }
        method::SYSTEM_METRICS => {
            return handle_system_metrics(req.id, *client_source, ctx).await;
        }
        _ => {}
    }

    if PluginSupervisor::handles_method(&req.method) {
        return ctx.plugins.handle_request(&req).await;
    }
    if ScriptHost::handles_method(&req.method) {
        return ctx.scripts.handle_request(&req).await;
    }
    if req.method == method::DSP_PLUGINS_LIST {
        return handle_dsp_plugins_list(req.id, Arc::clone(&ctx.dsp_host)).await;
    }
    if req.method == method::DSP_PLUGINS_PARAMS {
        return handle_dsp_plugins_params(&req, Arc::clone(&ctx.dsp_host)).await;
    }

    let outcome = ctx.engine.handle_request(*client_source, req).await;

    for event in outcome.events {
        send_event_bounded(&ctx.events_tx, event);
    }
    outcome.response
}

async fn handle_system_metrics(
    req_id: klang_protocol::RequestId,
    client_source: ClientSource,
    ctx: &ConnectionCtx,
) -> RpcResponse {
    let status_req = RpcRequest::without_params(req_id.clone(), method::SYSTEM_STATUS);
    let status_outcome = ctx.engine.handle_request(client_source, status_req).await;
    let audio: AudioStatus = match status_outcome.response.outcome {
        RpcOutcome::Result(val) => match serde_json::from_value(val) {
            Ok(status) => status,
            Err(err) => {
                return RpcResponse::err(
                    Some(req_id),
                    RpcError::new(
                        RpcErrorCode::INTERNAL_ERROR,
                        format!("decoding audio status failed: {err}"),
                    ),
                );
            }
        },
        RpcOutcome::Error(err) => return RpcResponse::err(Some(req_id), err),
    };

    let peers = ctx.broker.snapshot_peers();
    let plugins = ctx.plugins.list();
    match spawn_blocking_limited(move || {
        crate::metrics::collect_system_metrics(audio, peers.services, &plugins, peers.clients)
    })
    .await
    {
        Ok(metrics) => RpcResponse::from_serializable(req_id, &metrics),
        Err(err) => RpcResponse::err(
            Some(req_id),
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("metrics task failed: {err}"),
            ),
        ),
    }
}

/// The restart hand-over lives next to `control.sock` in the private runtime directory.
pub(crate) fn resume_path_for(socket_path: &Path) -> PathBuf {
    socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(klang_config::RESUME_FILE_NAME)
}

async fn write_resume_state(ctx: &ConnectionCtx) -> Result<(), RpcError> {
    let Some(path) = ctx.lifecycle.resume_path().map(Path::to_path_buf) else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "control socket is not bound yet",
        ));
    };
    let state = ctx.engine.export_resume_state().await?;
    spawn_blocking_limited(move || klang_config::save_resume_state(&path, &state))
        .await
        .map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("hand-over write task failed: {err}"),
            )
        })?
        .map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("could not save live state for the restart: {err}"),
            )
        })
}

/// Saves the hand-over, announces the restart, and asks `handle_connection` to trigger shutdown
/// once the reply is flushed to the client.
///
/// Nothing restarts if the target binary is missing (in `Exec` mode) or the hand-over can't be
/// written, so unsaved edits are never dropped and the daemon never exits into a dead path.
async fn handle_restart(
    id: klang_protocol::RequestId,
    ctx: &ConnectionCtx,
    source: ClientSource,
) -> LineAction {
    if let Some(mode) = ctx.lifecycle.requested_restart() {
        return LineAction::Respond(RpcResponse::from_serializable(id, &RestartResult { mode }));
    }
    let mode = ctx.lifecycle.restart_mode();
    if mode == RestartMode::Exec && crate::lifecycle::exec_target().is_none() {
        return LineAction::Respond(RpcResponse::err(
            Some(id),
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                "the klangd binary is gone from its install path; reinstall it before restarting",
            ),
        ));
    }
    if let Err(err) = write_resume_state(ctx).await {
        return LineAction::Respond(RpcResponse::err(Some(id), err));
    }
    info!(?mode, ?source, "restart requested");
    send_event_bounded(
        &ctx.events_tx,
        EventNotification {
            revision: Revision(0),
            topic: EventTopic::Status,
            source,
            payload: serde_json::json!({ "action": "restarting", "mode": mode }),
        },
    );
    LineAction::RespondAndRestart(RpcResponse::from_serializable(id, &RestartResult { mode }))
}

async fn handle_dsp_plugins_list(
    id: klang_protocol::RequestId,
    dsp_host: Arc<dyn ExternalPluginHost>,
) -> RpcResponse {
    match spawn_blocking_limited(move || klang_engine::list_external_dsp_plugins(dsp_host.as_ref()))
        .await
    {
        Ok(list) => RpcResponse::from_serializable(id, &list),
        Err(err) => RpcResponse::err(
            Some(id),
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("plugin discovery task failed: {err}"),
            ),
        ),
    }
}

async fn handle_dsp_plugins_params(
    req: &RpcRequest,
    dsp_host: Arc<dyn ExternalPluginHost>,
) -> RpcResponse {
    let parsed: klang_protocol::DspPluginParamsRequest = match req.parse_params() {
        Ok(parsed) => parsed,
        Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
    };
    let id = req.id.clone();
    match spawn_blocking_limited(move || {
        klang_engine::inspect_external_dsp_plugin_params(dsp_host.as_ref(), &parsed)
    })
    .await
    {
        Ok(Ok(list)) => RpcResponse::from_serializable(id, &list),
        Ok(Err(err)) => RpcResponse::err(Some(id), err),
        Err(err) => RpcResponse::err(
            Some(id),
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("plugin parameter inspection task failed: {err}"),
            ),
        ),
    }
}

#[derive(Clone, Copy)]
enum SubscriptionOp {
    Subscribe,
    Unsubscribe,
}

fn handle_subscription(
    req: &RpcRequest,
    subscribed: &mut HashSet<EventTopic>,
    op: SubscriptionOp,
) -> RpcResponse {
    let parsed: SubscribeParams = match req.parse_params() {
        Ok(p) => p,
        Err(err) => return RpcResponse::err(Some(req.id.clone()), err),
    };
    for topic in parsed.topics {
        match op {
            SubscriptionOp::Subscribe => {
                subscribed.insert(topic);
            }
            SubscriptionOp::Unsubscribe => {
                subscribed.remove(&topic);
            }
        }
    }
    RpcResponse::ok_null(req.id.clone())
}

async fn write_response_line(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    response: &RpcResponse,
) -> Result<()> {
    match encode_line(response) {
        Ok(encoded) => {
            writer.write_all(encoded.as_bytes()).await?;
            writer.flush().await?;
            Ok(())
        }
        Err(err) => {
            let fallback = RpcResponse::err(
                response.id.clone(),
                RpcError::new(
                    RpcErrorCode::INTERNAL_ERROR,
                    format!("failed to encode response: {err}"),
                ),
            );
            write_json_line(writer, &fallback).await
        }
    }
}

async fn write_json_line<T: serde::Serialize + Sync>(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    value: &T,
) -> Result<()> {
    let encoded = encode_line(value)?;
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}
