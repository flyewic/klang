//! Tokio NDJSON JSON-RPC 2.0 Unix-domain socket server for `klangd`.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, bail};
use klang_dsp::ExternalPluginHost;
use klang_protocol::{
    ClientSource, EventNotification, EventTopic, HelloParams, HelloResult, MAX_LINE_BYTES,
    RpcError, RpcErrorCode, RpcNotification, RpcOutcome, RpcRequest, RpcResponse, SubscribeParams,
    WireMessage, default_runtime_dir, encode_line, methods::method,
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use crate::broker::{LEASE_SWEEP_INTERVAL, ServiceBroker};
use crate::engine_actor::EngineHandle;
use crate::plugins::PluginSupervisor;
use crate::scripts::ScriptHost;

pub(crate) const EVENT_BROADCAST_CAPACITY: usize = 256;
const CONNECTION_WRITER_CAPACITY: usize = 64;
static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) struct ConnectionCtx {
    pub(crate) engine: EngineHandle,
    pub(crate) plugins: PluginSupervisor,
    pub(crate) scripts: ScriptHost,
    pub(crate) broker: ServiceBroker,
    pub(crate) dsp_host: Arc<dyn ExternalPluginHost>,
    pub(crate) events_tx: broadcast::Sender<EventNotification>,
}

/// Binds `control.sock` and serves clients until `shutdown_rx` resolves.
///
/// Ensures the parent directory exists (applying `0700` only to newly created directories or the
/// dedicated Klang runtime directory), refuses startup if another `klangd` is already listening,
/// removes stale socket files before binding, calls [`KlangEngine::shutdown`] on exit, and unlinks
/// the socket.
pub(crate) async fn serve_control_socket(
    socket_path: &Path,
    ctx: ConnectionCtx,
    mut shutdown_rx: oneshot::Receiver<()>,
) -> Result<()> {
    prepare_socket_dir(socket_path)?;
    ensure_socket_path_available(socket_path).await?;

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
                        let conn_ctx = ctx.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, conn_ctx).await;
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

    let created = !parent.exists();
    if created {
        fs::create_dir_all(&parent)
            .with_context(|| format!("creating runtime dir {}", parent.display()))?;
    }

    if created || parent == default_runtime_dir() {
        verify_owned_directory(&parent)?;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting 0700 permissions on {}", parent.display()))?;
    }
    Ok(())
}

/// Ensures the runtime directory is a real directory owned by the current user (not a symlink
/// or another user's directory, preventing `/tmp/klang-$USER` pre-creation hijacking).
fn verify_owned_directory(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)
        .with_context(|| format!("inspecting runtime dir {}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        bail!(
            "refusing to use non-directory or symlink runtime path {}",
            dir.display()
        );
    }
    let self_meta =
        fs::metadata("/proc/self").context("reading /proc/self to verify runtime dir ownership")?;
    if meta.uid() != self_meta.uid() {
        bail!(
            "runtime dir {} is owned by uid {}, expected uid {}",
            dir.display(),
            meta.uid(),
            self_meta.uid()
        );
    }
    Ok(())
}

pub(crate) async fn ensure_socket_path_available(socket_path: &Path) -> Result<()> {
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

    match UnixStream::connect(socket_path).await {
        Ok(_) => {
            bail!(
                "another klangd instance is already listening at {}",
                socket_path.display()
            );
        }
        // A reset or abort means the listener went away while we connected (e.g. a copy of
        // its fd lingered in a forked child until `exec`): nobody is serving, so it is stale.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ) =>
        {
            match fs::remove_file(socket_path) {
                Ok(()) => Ok(()),
                Err(rm_err) if rm_err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(rm_err) => Err(rm_err)
                    .with_context(|| format!("removing stale socket at {}", socket_path.display())),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err)
            .with_context(|| format!("probing existing socket at {}", socket_path.display())),
    }
}

async fn handle_connection(stream: UnixStream, ctx: ConnectionCtx) {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let (writer_tx, mut writer_rx) = mpsc::channel::<WireMessage>(CONNECTION_WRITER_CAPACITY);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = writer_rx.recv().await {
            let res = match &msg {
                WireMessage::Response(resp) => write_response_line(&mut write_half, resp).await,
                WireMessage::Request(req) => write_json_line(&mut write_half, req).await,
                WireMessage::Notification(notif) => write_json_line(&mut write_half, notif).await,
            };
            if res.is_err() {
                break;
            }
        }
    });

    let mut events_rx = ctx.events_tx.subscribe();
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
        let mut bounded = (&mut reader).take(remaining);
        tokio::select! {
            read_res = bounded.read_until(b'\n', &mut buf) => {
                match read_res {
                    Ok(0) => break,
                    Err(err) => {
                        debug!(error = %err, "client socket read error");
                        break;
                    }
                    Ok(_) => {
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
                        buf.clear();
                        match action {
                            LineAction::None => {}
                            LineAction::Respond(response) => {
                                if writer_tx.send(WireMessage::Response(response)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            event_res = events_rx.recv() => {
                match event_res {
                    Ok(event) if subscribed.contains(&event.topic) => {
                        if let Ok(notif) = RpcNotification::new(method::EVENTS_NOTIFY, &event)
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

enum LineAction {
    None,
    Respond(RpcResponse),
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
        && let Ok(resp) = serde_json::from_value::<RpcResponse>(raw_json.clone())
        && resp.validate().is_ok()
    {
        ctx.broker.complete_response(conn_id, resp);
        return LineAction::None;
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
        tokio::spawn(async move {
            let resp = broker.proxy_if_registered(&req).await.unwrap_or_else(|| {
                RpcResponse::err(
                    Some(req.id),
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

    LineAction::Respond(dispatch_builtin_request(req, ctx, client_source, subscribed).await)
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
        LineAction::Respond(resp) => resp,
        LineAction::None => RpcResponse::ok_null(0_i64),
    }
}

async fn dispatch_builtin_request(
    req: RpcRequest,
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
            if let Some(params) = &req.params
                && let Ok(hello) = serde_json::from_value::<HelloParams>(params.clone())
            {
                *client_source = hello.source;
            }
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
        return handle_dsp_plugins_params(req.id, req.params, Arc::clone(&ctx.dsp_host)).await;
    }

    let outcome = ctx.engine.handle_request(*client_source, req).await;

    for event in outcome.events {
        drop(ctx.events_tx.send(event));
    }
    outcome.response
}

async fn handle_dsp_plugins_list(
    id: klang_protocol::RequestId,
    dsp_host: Arc<dyn ExternalPluginHost>,
) -> RpcResponse {
    match tokio::task::spawn_blocking(move || dsp_host.discover()).await {
        Ok(discovered) => {
            let list: Vec<klang_protocol::DspPluginInfo> = discovered
                .into_iter()
                .map(|d| klang_protocol::DspPluginInfo {
                    id: d.id,
                    name: d.name,
                    format: match d.format {
                        klang_dsp::ExternalPluginFormat::Clap => {
                            klang_protocol::DspPluginFormat::Clap
                        }
                        klang_dsp::ExternalPluginFormat::Lv2 => {
                            klang_protocol::DspPluginFormat::Lv2
                        }
                    },
                    bundle_path: d.bundle_path.display().to_string(),
                    vendor: d.vendor,
                    version: d.version,
                })
                .collect();
            match serde_json::to_value(list) {
                Ok(val) => RpcResponse {
                    jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
                    id: Some(id),
                    outcome: RpcOutcome::Result(val),
                },
                Err(err) => RpcResponse::err(
                    Some(id),
                    RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()),
                ),
            }
        }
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
    id: klang_protocol::RequestId,
    params: Option<Value>,
    dsp_host: Arc<dyn ExternalPluginHost>,
) -> RpcResponse {
    let req: klang_protocol::DspPluginParamsRequest = match params
        .ok_or_else(|| "missing params".to_owned())
        .and_then(|v| serde_json::from_value(v).map_err(|err| err.to_string()))
    {
        Ok(req) => req,
        Err(msg) => {
            return RpcResponse::err(Some(id), RpcError::new(RpcErrorCode::INVALID_PARAMS, msg));
        }
    };
    let fmt = match req.format {
        klang_protocol::DspPluginFormat::Clap => klang_dsp::ExternalPluginFormat::Clap,
        klang_protocol::DspPluginFormat::Lv2 => klang_dsp::ExternalPluginFormat::Lv2,
    };
    match tokio::task::spawn_blocking(move || dsp_host.inspect_params(fmt, &req.plugin_id)).await {
        Ok(Ok(discovered)) => {
            let list: Vec<klang_protocol::DspPluginParamInfo> = discovered
                .into_iter()
                .map(|d| klang_protocol::DspPluginParamInfo {
                    id: d.id,
                    name: d.name,
                    min: d.min,
                    max: d.max,
                    default: d.default,
                    current: d.current,
                    is_toggle: d.is_toggle,
                    is_stepped: d.is_stepped,
                    unit: d.unit,
                })
                .collect();
            match serde_json::to_value(list) {
                Ok(val) => RpcResponse {
                    jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
                    id: Some(id),
                    outcome: RpcOutcome::Result(val),
                },
                Err(err) => RpcResponse::err(
                    Some(id),
                    RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()),
                ),
            }
        }
        Ok(Err(err)) => {
            let code = match err {
                klang_dsp::ExternalPluginError::NotFound(_) => RpcErrorCode::NOT_FOUND,
                klang_dsp::ExternalPluginError::InvalidId(_) => RpcErrorCode::INVALID_PARAMS,
                klang_dsp::ExternalPluginError::LoadFailed(_)
                | klang_dsp::ExternalPluginError::HostUnavailable(_) => {
                    RpcErrorCode::INTERNAL_ERROR
                }
            };
            RpcResponse::err(Some(id), RpcError::new(code, err.to_string()))
        }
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
    let params = req.params.clone().unwrap_or(Value::Null);
    let parsed: SubscribeParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(err) => {
            return RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()),
            );
        }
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
