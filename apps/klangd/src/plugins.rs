//! Tier 1 out-of-process integration plugin supervisor for `klangd`.
//!
//! Discovers `plugin.toml` manifests, spawns enabled plugins in their own process group
//! with standard `KLANG_*` environment variables, drains `stderr` into a bounded ring
//! buffer for `plugins.logs` (handling arbitrary bytes safely), supervises exits with
//! bounded exponential backoff, and terminates process groups gracefully (`SIGTERM` with
//! grace timeout, then `SIGKILL`) on disable, reload, or daemon shutdown.
//!
//! Note: plugin enable state is runtime-only and is not persisted across `klangd` restarts.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use klang_config::{DiscoveredPlugin, PluginRestartConfig, discover_plugins};
use klang_protocol::{
    PluginIdParams, PluginInfo, PluginLogsParams, PluginLogsResult, PluginRestartPolicy,
    PluginRuntimeState, RpcError, RpcErrorCode, RpcRequest, RpcResponse, methods::method,
};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio::task::JoinHandle;
use tracing::{info, warn};

const MAX_LOG_LINES: usize = 500;
const MAX_LOG_LINE_BYTES: u64 = 4096;
const DEFAULT_LOG_LINES: usize = 100;
const BASE_BACKOFF_SECS: u64 = 1;
const MAX_BACKOFF_SECS: u64 = 16;
const HEALTHY_RUN_SECS: u64 = 60;
const STOP_GRACE_MS: u64 = 2000;
const SHUTDOWN_WAIT_SECS: u64 = 3;
const KILL_COMMAND_PATH: &str = "/usr/bin:/bin";
const PROCESS_GROUP_SWEEP_ATTEMPTS: usize = 20;
const PROCESS_GROUP_SWEEP_INTERVAL_MS: u64 = 10;

struct SupervisedPlugin {
    discovered: DiscoveredPlugin,
    enabled: bool,
    state: PluginRuntimeState,
    pid: Option<u32>,
    restarts: u32,
    last_error: Option<String>,
    logs: Arc<Mutex<VecDeque<String>>>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    generation: u64,
}

impl SupervisedPlugin {
    fn from_discovered(discovered: DiscoveredPlugin) -> Self {
        Self {
            discovered,
            enabled: false,
            state: PluginRuntimeState::Stopped,
            pid: None,
            restarts: 0,
            last_error: None,
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
            stop_tx: None,
            task: None,
            generation: 0,
        }
    }

    fn is_active(&self) -> bool {
        matches!(
            self.state,
            PluginRuntimeState::Running | PluginRuntimeState::Backoff
        ) && self.stop_tx.is_some()
    }

    fn info(&self) -> PluginInfo {
        let p = &self.discovered.manifest.plugin;
        PluginInfo {
            id: p.id.clone(),
            name: p.name.clone(),
            version: p.version.clone(),
            description: p.description.clone(),
            api_version: p.api_version.clone(),
            restart: map_restart(self.discovered.manifest.runtime.restart),
            enabled: self.enabled,
            state: self.state,
            pid: self.pid,
            restarts: self.restarts,
            last_error: self.last_error.clone(),
        }
    }
}

const fn map_restart(cfg: PluginRestartConfig) -> PluginRestartPolicy {
    match cfg {
        PluginRestartConfig::Never => PluginRestartPolicy::Never,
        PluginRestartConfig::OnFailure => PluginRestartPolicy::OnFailure,
        PluginRestartConfig::Always => PluginRestartPolicy::Always,
    }
}

/// Async supervisor managing all discovered Tier 1 integration plugins.
#[derive(Clone)]
pub(crate) struct PluginSupervisor {
    inner: Arc<Mutex<BTreeMap<String, SupervisedPlugin>>>,
    /// Serializes enable/disable/reload transitions so a replacement is not spawned until the
    /// previous supervisor task and process group have fully terminated.
    op_lock: Arc<AsyncMutex<()>>,
    search_dirs: Arc<[PathBuf]>,
    control_socket: PathBuf,
    telemetry_socket: PathBuf,
    config_root: PathBuf,
}

impl PluginSupervisor {
    /// Creates a new [`PluginSupervisor`] and discovers manifests from `search_dirs`.
    pub(crate) fn new(
        search_dirs: Vec<PathBuf>,
        control_socket: PathBuf,
        telemetry_socket: PathBuf,
        config_root: PathBuf,
    ) -> Self {
        let mut map = BTreeMap::new();
        for discovered in discover_plugins(&search_dirs) {
            let id = discovered.manifest.plugin.id.clone();
            map.insert(id, SupervisedPlugin::from_discovered(discovered));
        }
        Self {
            inner: Arc::new(Mutex::new(map)),
            op_lock: Arc::new(AsyncMutex::new(())),
            search_dirs: Arc::from(search_dirs),
            control_socket,
            telemetry_socket,
            config_root,
        }
    }

    fn lock_plugins(&self) -> Result<MutexGuard<'_, BTreeMap<String, SupervisedPlugin>>, RpcError> {
        self.inner.lock().map_err(|err| {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, format!("plugin lock: {err}"))
        })
    }

    /// Returns `true` if `method_name` belongs to the `plugins.*` namespace.
    pub(crate) fn handles_method(method_name: &str) -> bool {
        matches!(
            method_name,
            method::PLUGINS_LIST
                | method::PLUGINS_STATUS
                | method::PLUGINS_ENABLE
                | method::PLUGINS_DISABLE
                | method::PLUGINS_RELOAD
                | method::PLUGINS_LOGS
        )
    }

    /// Dispatches a `plugins.*` JSON-RPC request.
    pub(crate) async fn handle_request(&self, req: &RpcRequest) -> RpcResponse {
        match req.method.as_str() {
            method::PLUGINS_LIST => RpcResponse::from_serializable(req.id.clone(), &self.list()),
            method::PLUGINS_STATUS => match req
                .parse_params::<PluginIdParams>()
                .and_then(|p| self.status(&p.id))
            {
                Ok(info) => RpcResponse::from_serializable(req.id.clone(), &info),
                Err(err) => RpcResponse::err(Some(req.id.clone()), err),
            },
            method::PLUGINS_ENABLE => match req.parse_params::<PluginIdParams>() {
                Ok(p) => match self.enable(&p.id).await {
                    Ok(info) => RpcResponse::from_serializable(req.id.clone(), &info),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                },
                Err(err) => RpcResponse::err(Some(req.id.clone()), err),
            },
            method::PLUGINS_DISABLE => match req.parse_params::<PluginIdParams>() {
                Ok(p) => match self.disable(&p.id).await {
                    Ok(info) => RpcResponse::from_serializable(req.id.clone(), &info),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                },
                Err(err) => RpcResponse::err(Some(req.id.clone()), err),
            },
            method::PLUGINS_RELOAD => match req.parse_params::<PluginIdParams>() {
                Ok(p) => match self.reload(&p.id).await {
                    Ok(info) => RpcResponse::from_serializable(req.id.clone(), &info),
                    Err(err) => RpcResponse::err(Some(req.id.clone()), err),
                },
                Err(err) => RpcResponse::err(Some(req.id.clone()), err),
            },
            method::PLUGINS_LOGS => match req
                .parse_params::<PluginLogsParams>()
                .and_then(|p| self.logs(&p.id, p.lines.unwrap_or(DEFAULT_LOG_LINES)))
            {
                Ok(logs) => RpcResponse::from_serializable(req.id.clone(), &logs),
                Err(err) => RpcResponse::err(Some(req.id.clone()), err),
            },
            _ => RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(
                    RpcErrorCode::METHOD_NOT_FOUND,
                    format!("unknown plugin method {}", req.method),
                ),
            ),
        }
    }

    /// Lists all discovered plugins (refreshing discovery for stopped or new manifests).
    pub(crate) fn list(&self) -> Vec<PluginInfo> {
        self.refresh_discovery();
        self.inner
            .lock()
            .map_or_default(|g| g.values().map(SupervisedPlugin::info).collect())
    }

    /// Returns status for a single plugin ID.
    pub(crate) fn status(&self, id: &str) -> Result<PluginInfo, RpcError> {
        self.refresh_discovery();
        let guard = self.lock_plugins()?;
        guard
            .get(id)
            .map(SupervisedPlugin::info)
            .ok_or_else(|| RpcError::new(RpcErrorCode::NOT_FOUND, format!("unknown plugin {id:?}")))
    }

    async fn await_task(id: &str, mut handle: JoinHandle<()>) -> Option<JoinHandle<()>> {
        if tokio::time::timeout(Duration::from_secs(SHUTDOWN_WAIT_SECS), &mut handle)
            .await
            .is_ok()
        {
            None
        } else {
            warn!(plugin = %id, "plugin supervisor task did not exit before timeout");
            Some(handle)
        }
    }

    fn restore_task(&self, id: &str, handle: JoinHandle<()>) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.get_mut(id)
        {
            entry.task = Some(handle);
        }
    }

    /// Enables and spawns supervision for `id`, waiting for any prior task to terminate first.
    pub(crate) async fn enable(&self, id: &str) -> Result<PluginInfo, RpcError> {
        let _op = self.op_lock.lock().await;
        self.enable_locked(id).await
    }

    async fn enable_locked(&self, id: &str) -> Result<PluginInfo, RpcError> {
        self.refresh_discovery();
        let old_task = {
            let mut guard = self.lock_plugins()?;
            let entry = guard.get_mut(id).ok_or_else(|| {
                RpcError::new(RpcErrorCode::NOT_FOUND, format!("unknown plugin {id:?}"))
            })?;
            if entry.is_active() {
                return Ok(entry.info());
            }
            if let Some(tx) = entry.stop_tx.take()
                && tx.send(()).is_err()
            {
                // Supervisor task already exited.
            }
            entry.task.take()
        };
        if let Some(handle) = old_task
            && let Some(still_running) = Self::await_task(id, handle).await
        {
            self.restore_task(id, still_running);
            return Err(RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("plugin {id:?} did not stop in time"),
            ));
        }

        let mut guard = self.lock_plugins()?;
        let entry = guard.get_mut(id).ok_or_else(|| {
            RpcError::new(RpcErrorCode::NOT_FOUND, format!("unknown plugin {id:?}"))
        })?;
        if entry.is_active() {
            return Ok(entry.info());
        }
        let (stop_tx, stop_rx) = oneshot::channel();
        entry.generation = entry.generation.wrapping_add(1);
        let generation = entry.generation;
        entry.enabled = true;
        entry.restarts = 0;
        entry.last_error = None;
        entry.state = PluginRuntimeState::Running;
        entry.stop_tx = Some(stop_tx);
        let discovered = entry.discovered.clone();
        let logs = Arc::clone(&entry.logs);

        let sup = self.clone();
        let plugin_id = id.to_owned();
        let handle = tokio::spawn(async move {
            sup.supervise_loop(plugin_id, generation, discovered, logs, stop_rx)
                .await;
        });
        entry.task = Some(handle);
        Ok(entry.info())
    }

    async fn disable_locked(&self, id: &str) -> Result<PluginInfo, RpcError> {
        let (info, old_task) = {
            let mut guard = self.lock_plugins()?;
            let entry = guard.get_mut(id).ok_or_else(|| {
                RpcError::new(RpcErrorCode::NOT_FOUND, format!("unknown plugin {id:?}"))
            })?;
            entry.generation = entry.generation.wrapping_add(1);
            entry.enabled = false;
            entry.state = PluginRuntimeState::Stopped;
            entry.pid = None;
            if let Some(tx) = entry.stop_tx.take()
                && tx.send(()).is_err()
            {
                // Supervisor task already exited.
            }
            (entry.info(), entry.task.take())
        };
        if let Some(handle) = old_task
            && let Some(still_running) = Self::await_task(id, handle).await
        {
            self.restore_task(id, still_running);
            return Err(RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("plugin {id:?} did not stop in time"),
            ));
        }
        Ok(info)
    }

    /// Disables and stops supervision for `id`, waiting for its task and process group to exit.
    pub(crate) async fn disable(&self, id: &str) -> Result<PluginInfo, RpcError> {
        let _op = self.op_lock.lock().await;
        self.disable_locked(id).await
    }

    /// Reloads the manifest for `id` and restarts it if currently enabled, waiting for the
    /// previous supervisor task to exit before spawning the replacement.
    pub(crate) async fn reload(&self, id: &str) -> Result<PluginInfo, RpcError> {
        let _op = self.op_lock.lock().await;
        let (was_enabled, old_task) = {
            let mut guard = self.lock_plugins()?;
            let entry = guard.get_mut(id).ok_or_else(|| {
                RpcError::new(RpcErrorCode::NOT_FOUND, format!("unknown plugin {id:?}"))
            })?;
            let enabled = entry.enabled;
            entry.generation = entry.generation.wrapping_add(1);
            entry.enabled = false;
            entry.state = PluginRuntimeState::Stopped;
            entry.pid = None;
            if let Some(tx) = entry.stop_tx.take()
                && tx.send(()).is_err()
            {
                // Supervisor task already exited.
            }
            (enabled, entry.task.take())
        };
        if let Some(handle) = old_task
            && let Some(still_running) = Self::await_task(id, handle).await
        {
            self.restore_task(id, still_running);
            return Err(RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("plugin {id:?} did not stop before reload"),
            ));
        }
        self.refresh_discovery();
        if was_enabled {
            self.enable_locked(id).await
        } else {
            self.status(id)
        }
    }

    /// Returns the most recent `max_lines` captured stderr lines for `id`.
    pub(crate) fn logs(&self, id: &str, max_lines: usize) -> Result<PluginLogsResult, RpcError> {
        let guard = self.lock_plugins()?;
        let entry = guard.get(id).ok_or_else(|| {
            RpcError::new(RpcErrorCode::NOT_FOUND, format!("unknown plugin {id:?}"))
        })?;
        let lines = entry.logs.lock().map_or_default(|buf| {
            let skip = buf.len().saturating_sub(max_lines);
            buf.iter().skip(skip).cloned().collect()
        });
        Ok(PluginLogsResult {
            id: id.to_owned(),
            lines,
        })
    }

    /// Stops all running plugins and waits (up to a bounded grace timeout) for them to exit.
    pub(crate) async fn shutdown_all(&self) {
        let _op = self.op_lock.lock().await;
        let handles: Vec<JoinHandle<()>> = if let Ok(mut guard) = self.inner.lock() {
            let mut tasks = Vec::new();
            for entry in guard.values_mut() {
                entry.generation = entry.generation.wrapping_add(1);
                entry.enabled = false;
                entry.state = PluginRuntimeState::Stopped;
                entry.pid = None;
                if let Some(tx) = entry.stop_tx.take()
                    && tx.send(()).is_err()
                {
                    // Supervisor task already exited.
                }
                if let Some(handle) = entry.task.take() {
                    tasks.push(handle);
                }
            }
            tasks
        } else {
            Vec::new()
        };

        if tokio::time::timeout(Duration::from_secs(SHUTDOWN_WAIT_SECS), async {
            for handle in handles {
                drop(handle.await);
            }
        })
        .await
        .is_err()
        {
            warn!("one or more plugin supervisor tasks did not finish within shutdown timeout");
        }
    }

    fn refresh_discovery(&self) {
        let discovered = discover_plugins(&self.search_dirs);
        let seen: HashSet<String> = discovered
            .iter()
            .map(|p| p.manifest.plugin.id.clone())
            .collect();

        if let Ok(mut guard) = self.inner.lock() {
            // Remove manifests that were deleted or became invalid if not currently active.
            guard.retain(|id, entry| entry.is_active() || seen.contains(id));

            for plugin in discovered {
                let id = plugin.manifest.plugin.id.clone();
                if let Some(existing) = guard.get_mut(&id) {
                    if !existing.is_active() {
                        existing.discovered = plugin;
                    }
                } else {
                    guard.insert(id, SupervisedPlugin::from_discovered(plugin));
                }
            }
        }
    }

    fn build_command(&self, id: &str, discovered: &DiscoveredPlugin) -> Command {
        const ALLOWED_ENV: &[&str] = &[
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "XDG_RUNTIME_DIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "PIPEWIRE_REMOTE",
            "WAYLAND_DISPLAY",
            "DISPLAY",
            "DBUS_SESSION_BUS_ADDRESS",
        ];

        let mut cmd = Command::new(&discovered.executable);
        if let Some(args) = discovered.manifest.runtime.command.get(1..) {
            cmd.args(args);
        }
        cmd.env_clear();
        for key in ALLOWED_ENV {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        cmd.current_dir(&discovered.dir)
            .env("KLANG_SOCKET", &self.control_socket)
            .env("KLANG_TELEMETRY_SOCKET", &self.telemetry_socket)
            .env("KLANG_PLUGIN_ID", id)
            .env(
                "KLANG_PLUGIN_CONFIG",
                self.config_root.join("plugins").join(format!("{id}.toml")),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        cmd
    }

    async fn supervise_loop(
        self,
        id: String,
        generation: u64,
        discovered: DiscoveredPlugin,
        logs: Arc<Mutex<VecDeque<String>>>,
        mut stop_rx: oneshot::Receiver<()>,
    ) {
        let restart_policy = discovered.manifest.runtime.restart;
        let max_restarts = discovered.manifest.runtime.max_restarts;
        let mut restarts = 0_u32;

        loop {
            let mut cmd = self.build_command(&id, &discovered);
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => {
                    warn!(plugin = %id, error = %err, "failed to spawn plugin");
                    self.finish_task(
                        &id,
                        generation,
                        PluginRuntimeState::Failed,
                        restarts,
                        Some(format!("spawn failed: {err}")),
                    );
                    return;
                }
            };

            let started_at = Instant::now();
            let pid = child.id();
            info!(plugin = %id, ?pid, "started integration plugin");
            self.update_state(
                &id,
                generation,
                PluginRuntimeState::Running,
                pid,
                restarts,
                None,
            );

            if let Some(stderr) = child.stderr.take() {
                spawn_stderr_drainer(stderr, Arc::clone(&logs));
            }

            let exit_status = tokio::select! {
                _ = &mut stop_rx => {
                    terminate_child_group(&mut child, pid).await;
                    self.finish_task(&id, generation, PluginRuntimeState::Stopped, restarts, None);
                    return;
                }
                status = child.wait() => status,
            };

            // Even when the leader exited on its own, descendants may remain in its process
            // group; sweep the group before considering the run finished or restarting.
            if let Some(pgid) = pid {
                sweep_process_group(pgid).await;
            }

            if started_at.elapsed() >= Duration::from_secs(HEALTHY_RUN_SECS) {
                restarts = 0;
            }

            let (clean_exit, err_msg) = match exit_status {
                Ok(st) if st.success() => (true, None),
                Ok(st) => (false, Some(format!("exited with status {st}"))),
                Err(err) => (false, Some(format!("wait error: {err}"))),
            };

            let should_restart = match restart_policy {
                PluginRestartConfig::Never => false,
                PluginRestartConfig::OnFailure => !clean_exit,
                PluginRestartConfig::Always => true,
            };

            if !should_restart {
                let final_state = if clean_exit {
                    PluginRuntimeState::Stopped
                } else {
                    PluginRuntimeState::Failed
                };
                self.finish_task(&id, generation, final_state, restarts, err_msg);
                return;
            }

            if restarts >= max_restarts {
                self.finish_task(
                    &id,
                    generation,
                    PluginRuntimeState::Failed,
                    restarts,
                    Some(format!("exceeded max_restarts ({max_restarts})")),
                );
                return;
            }

            let delay_secs = (BASE_BACKOFF_SECS << restarts.min(4)).min(MAX_BACKOFF_SECS);
            restarts = restarts.saturating_add(1);
            self.update_state(
                &id,
                generation,
                PluginRuntimeState::Backoff,
                None,
                restarts,
                err_msg,
            );

            tokio::select! {
                _ = &mut stop_rx => {
                    self.finish_task(&id, generation, PluginRuntimeState::Stopped, restarts, None);
                    return;
                }
                () = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
            }
        }
    }

    fn update_state(
        &self,
        id: &str,
        generation: u64,
        state: PluginRuntimeState,
        pid: Option<u32>,
        restarts: u32,
        last_error: Option<String>,
    ) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.get_mut(id)
            && entry.generation == generation
        {
            entry.state = state;
            entry.pid = pid;
            entry.restarts = restarts;
            entry.last_error = last_error;
        }
    }

    fn finish_task(
        &self,
        id: &str,
        generation: u64,
        state: PluginRuntimeState,
        restarts: u32,
        last_error: Option<String>,
    ) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(entry) = guard.get_mut(id)
            && entry.generation == generation
        {
            entry.enabled = false;
            entry.state = state;
            entry.pid = None;
            entry.restarts = restarts;
            entry.last_error = last_error;
            entry.stop_tx = None;
            entry.task = None;
        }
    }
}

fn spawn_stderr_drainer(
    stderr: tokio::process::ChildStderr,
    log_buf: Arc<Mutex<VecDeque<String>>>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::with_capacity(256);
        loop {
            buf.clear();
            let mut bounded = (&mut reader).take(MAX_LOG_LINE_BYTES);
            match bounded.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned();
                    if let Ok(mut guard) = log_buf.lock() {
                        if guard.len() >= MAX_LOG_LINES {
                            guard.pop_front();
                        }
                        guard.push_back(line);
                    }
                }
            }
        }
    });
}

async fn terminate_child_group(child: &mut Child, pid: Option<u32>) {
    if let Some(pgid) = pid
        && let Err(err) = signal_process_group(pgid, "-TERM").await
    {
        warn!(?pgid, error = %err, "failed to invoke `kill` for plugin process group SIGTERM");
    }
    let exited = tokio::time::timeout(Duration::from_millis(STOP_GRACE_MS), child.wait()).await;
    if exited.is_err() {
        if let Some(pgid) = pid
            && let Err(err) = signal_process_group(pgid, "-KILL").await
        {
            warn!(?pgid, error = %err, "failed to invoke `kill` for plugin process group SIGKILL");
        }
        drop(child.kill().await);
        drop(child.wait().await);
    }
    // The leader may have exited cleanly while children survived in its process group.
    if let Some(pgid) = pid {
        sweep_process_group(pgid).await;
    }
}

async fn sweep_process_group(pgid: u32) {
    for attempt in 0..PROCESS_GROUP_SWEEP_ATTEMPTS {
        if let Err(err) = signal_process_group(pgid, "-KILL").await {
            warn!(
                ?pgid,
                error = %err,
                "failed to invoke `kill` while sweeping plugin process group; cannot verify cleanup"
            );
            return;
        }
        match signal_process_group(pgid, "-0").await {
            Ok(false) => return,
            Ok(true) => {}
            Err(err) => {
                warn!(
                    ?pgid,
                    error = %err,
                    "failed to probe plugin process group with `kill`; cannot verify cleanup"
                );
                return;
            }
        }
        if attempt + 1 < PROCESS_GROUP_SWEEP_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(PROCESS_GROUP_SWEEP_INTERVAL_MS)).await;
        }
    }
    warn!(
        ?pgid,
        "plugin process group still present after cleanup sweep"
    );
}

async fn signal_process_group(pgid: u32, sig: &str) -> std::io::Result<bool> {
    let target = format!("-{pgid}");
    let path = std::env::var_os("PATH")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from(KILL_COMMAND_PATH));
    let status = Command::new("kill")
        .args([sig, "--", &target])
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await?;
    Ok(status.success())
}

#[cfg(test)]
mod tests {
    use klang_protocol::RpcOutcome;
    use serde_json::Value;

    use super::*;

    fn write_test_plugin(root: &std::path::Path, id: &str, cmd_body: &str) {
        let plugin_dir = root.join(id);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = format!(
            r#"
[plugin]
id = "{id}"
name = "Test Plugin"
version = "0.1.0"
description = "Test plugin"
api_version = "1"

[runtime]
command = ["/bin/sh", "-c", '''{cmd_body}''']
restart = "never"
"#
        );
        std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();
    }

    #[tokio::test]
    async fn supervisor_spawns_captures_stderr_logs_and_stops_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        write_test_plugin(
            &plugins_root,
            "echo-test",
            r"printf '\377bad-utf8\n' >&2; echo plugin-ready-$KLANG_PLUGIN_ID >&2; exec sleep 30",
        );

        let sup = PluginSupervisor::new(
            vec![plugins_root],
            dir.path().join("control.sock"),
            dir.path().join("telemetry.sock"),
            dir.path().join("cfg"),
        );

        let list = sup.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "echo-test");
        assert_eq!(list[0].state, PluginRuntimeState::Stopped);

        let enabled = sup.enable("echo-test").await.unwrap();
        assert!(enabled.enabled);

        let mut saw_log = false;
        for _ in 0..250 {
            let logs = sup.logs("echo-test", 50).unwrap();
            if logs.lines.iter().any(|l| l == "plugin-ready-echo-test") {
                saw_log = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            saw_log,
            "expected captured stderr line after non-UTF-8 line"
        );

        sup.shutdown_all().await;
        let status = sup.status("echo-test").unwrap();
        assert!(!status.enabled);
        assert_eq!(status.state, PluginRuntimeState::Stopped);
    }

    #[tokio::test]
    async fn enable_restarts_plugin_after_clean_natural_exit() {
        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        write_test_plugin(&plugins_root, "oneshot", "echo run-tick >&2");

        let sup = PluginSupervisor::new(
            vec![plugins_root],
            dir.path().join("control.sock"),
            dir.path().join("telemetry.sock"),
            dir.path().join("cfg"),
        );

        sup.enable("oneshot").await.unwrap();
        for _ in 0..250 {
            if sup.status("oneshot").unwrap().state == PluginRuntimeState::Stopped {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            sup.status("oneshot").unwrap().state,
            PluginRuntimeState::Stopped
        );

        // Re-enabling after natural exit must spawn a fresh run.
        sup.enable("oneshot").await.unwrap();
        let mut ticks = 0;
        for _ in 0..250 {
            ticks = sup
                .logs("oneshot", 50)
                .unwrap()
                .lines
                .iter()
                .filter(|l| l.as_str() == "run-tick")
                .count();
            if ticks >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ticks >= 2, "expected second run after re-enabling");
    }

    #[tokio::test]
    async fn handle_request_routes_errors_and_failed_plugin_respects_max_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        let plugin_dir = plugins_root.join("crasher");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            r#"
[plugin]
id = "crasher"
name = "Crasher"
version = "0.1.0"
api_version = "1"

[runtime]
command = ["/bin/sh", "-c", "exit 1"]
restart = "on-failure"
max_restarts = 0
"#,
        )
        .unwrap();

        let sup = PluginSupervisor::new(
            vec![plugins_root],
            dir.path().join("control.sock"),
            dir.path().join("telemetry.sock"),
            dir.path().join("cfg"),
        );

        let not_found_req = RpcRequest::new(
            1_i64,
            method::PLUGINS_STATUS,
            &serde_json::json!({ "id": "missing" }),
        )
        .unwrap();
        let resp = sup.handle_request(&not_found_req).await;
        assert!(matches!(
            resp.outcome,
            RpcOutcome::Error(ref e) if e.code == RpcErrorCode::NOT_FOUND
        ));

        let bad_params_req = RpcRequest::new(2_i64, method::PLUGINS_ENABLE, &Value::Null).unwrap();
        let bad_resp = sup.handle_request(&bad_params_req).await;
        assert!(matches!(
            bad_resp.outcome,
            RpcOutcome::Error(ref e) if e.code == RpcErrorCode::INVALID_PARAMS
        ));

        sup.enable("crasher").await.unwrap();
        for _ in 0..250 {
            let st = sup.status("crasher").unwrap();
            if st.state == PluginRuntimeState::Failed {
                assert!(!st.enabled, "failed plugin must clear enabled flag");
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("expected crasher to reach Failed state with max_restarts = 0");
    }

    #[tokio::test]
    async fn stderr_log_ring_evicts_oldest_lines_at_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        write_test_plugin(
            &plugins_root,
            "spammer",
            "i=0; while [ $i -lt 520 ]; do echo line-$i >&2; i=$((i+1)); done",
        );

        let sup = PluginSupervisor::new(
            vec![plugins_root],
            dir.path().join("control.sock"),
            dir.path().join("telemetry.sock"),
            dir.path().join("cfg"),
        );

        sup.enable("spammer").await.unwrap();
        for _ in 0..200 {
            let logs = sup.logs("spammer", 600).unwrap();
            if logs.lines.iter().any(|l| l == "line-519") {
                assert_eq!(logs.lines.len(), MAX_LOG_LINES);
                assert_eq!(logs.lines.first().map(String::as_str), Some("line-20"));
                assert_eq!(logs.lines.last().map(String::as_str), Some("line-519"));
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("expected spammer stderr ring to capture up to line-519");
    }

    fn process_is_gone(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return true;
        };
        let Some(close) = stat.rfind(')') else {
            return true;
        };
        let Some(state) = stat
            .get(close + 1..)
            .and_then(|rest| rest.trim_start().chars().next())
        else {
            return true;
        };
        matches!(state, 'Z' | 'X' | 'x')
    }

    fn read_pids(path: &std::path::Path) -> Vec<u32> {
        std::fs::read_to_string(path).map_or_default(|raw| {
            raw.split_whitespace()
                .filter_map(|field| field.parse::<u32>().ok())
                .collect()
        })
    }

    #[tokio::test]
    async fn natural_exit_sweeps_descendant_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        let descendant_pid = dir.path().join("descendant.pid");
        let body = format!(
            "sleep 30 & echo $! > '{}'; exit 0",
            descendant_pid.display()
        );
        write_test_plugin(&plugins_root, "orphan", &body);

        let sup = PluginSupervisor::new(
            vec![plugins_root],
            dir.path().join("control.sock"),
            dir.path().join("telemetry.sock"),
            dir.path().join("cfg"),
        );
        sup.enable("orphan").await.unwrap();
        for _ in 0..250 {
            if sup.status("orphan").unwrap().state == PluginRuntimeState::Stopped
                && descendant_pid.exists()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            sup.status("orphan").unwrap().state,
            PluginRuntimeState::Stopped
        );
        let raw_pid = std::fs::read_to_string(&descendant_pid).unwrap();
        let pid: u32 = raw_pid.trim().parse().unwrap();
        let mut gone = false;
        for _ in 0..500 {
            if process_is_gone(pid) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(gone, "descendant {pid} survived natural plugin exit");
    }

    #[tokio::test]
    async fn disable_waits_for_old_process_before_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let plugins_root = dir.path().join("plugins");
        let pid_log = dir.path().join("pids");
        let body = format!("echo $$ >> '{}'; exec sleep 30", pid_log.display());
        write_test_plugin(&plugins_root, "pid-log", &body);

        let sup = PluginSupervisor::new(
            vec![plugins_root],
            dir.path().join("control.sock"),
            dir.path().join("telemetry.sock"),
            dir.path().join("cfg"),
        );
        sup.enable("pid-log").await.unwrap();
        let mut first_pids = Vec::new();
        for _ in 0..250 {
            first_pids = read_pids(&pid_log);
            if !first_pids.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let old_pid = *first_pids.first().expect("plugin pid was not logged");

        sup.disable("pid-log").await.unwrap();
        assert!(
            process_is_gone(old_pid),
            "disable returned while old plugin process {old_pid} was still running"
        );

        sup.enable("pid-log").await.unwrap();
        let mut all_pids = Vec::new();
        for _ in 0..250 {
            all_pids = read_pids(&pid_log);
            if all_pids.len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(all_pids.len() >= 2, "replacement plugin never started");
        assert_ne!(all_pids.first().copied(), all_pids.last().copied());
        sup.shutdown_all().await;
    }
}
