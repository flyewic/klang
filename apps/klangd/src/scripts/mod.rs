//! Tier 2 sandboxed Luau automation script runtime for `klangd`.
//!
//! Runs strictly off the real-time audio thread (and off the Tokio control loop via
//! `spawn_blocking`). Each `.luau` script in `<config_root>/scripts/` executes inside
//! its own Luau sandbox (`StdLib::ALL_SAFE`, `require = nil`,
//! `lua.sandbox(true)`) with an 8 MiB memory ceiling, a 50 ms / 100k-interrupt
//! per-callback budget, a 100 ms per-event total budget, and typed `klang.*` bindings
//! documented by `klang.d.luau`.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use klang_protocol::{
    ClientSource, Decibels, EventNotification, EventTopic, ProfileNameParams, RequestId, RpcError,
    RpcErrorCode, RpcOutcome, RpcRequest, RpcResponse, ScriptCheckParams, ScriptCheckResult,
    ScriptInfo, ScriptTypesResult, SetGainParams, ToggleAction, ToggleTargetParams,
    methods::method,
};
use mlua::chunk::Compiler;
use mlua::serde::SerializeOptions;
use mlua::{
    Function, Lua, LuaOptions, LuaSerdeExt as _, RegistryKey, Result as LuaResult, StdLib, Value,
};
use serde_json::Value as JsonValue;
use tokio::sync::{Semaphore, broadcast};
use tracing::{debug, error, info, warn};

use crate::engine_actor::EngineHandle;
use crate::server::send_event_bounded;

/// Canonical `klang.d.luau` type definition contents for `luau-lsp` and `--!strict`.
pub(crate) const KLANG_LUAU_TYPES: &str = include_str!("../../assets/klang.d.luau");

const SCRIPT_MEMORY_LIMIT_BYTES: usize = 8 * 1024 * 1024;
const MAX_SCRIPT_BYTES: u64 = 256 * 1024;
const MAX_VM_INTERRUPTS: usize = 100_000;
const CALLBACK_BUDGET: Duration = Duration::from_millis(50);
const EVENT_TOTAL_BUDGET: Duration = Duration::from_millis(100);
const MAX_MUTATIONS_PER_CALLBACK: usize = 32;
const MAX_HOOKS_PER_SCRIPT: usize = 32;
const MAX_LOG_MSG_BYTES: usize = 512;
const MAX_CONCURRENT_SCRIPT_BLOCKING_TASKS: usize = 16;
const INTERRUPT_TIME_CHECK_INTERVAL: usize = 256;
static SCRIPT_BLOCKING_LIMIT: Semaphore =
    Semaphore::const_new(MAX_CONCURRENT_SCRIPT_BLOCKING_TASKS);

const fn is_hookable_topic(topic: EventTopic) -> bool {
    !matches!(topic, EventTopic::History)
}

fn is_valid_hook_event(name: &str) -> bool {
    EventTopic::ALL
        .iter()
        .copied()
        .filter(|&topic| is_hookable_topic(topic))
        .any(|topic| topic.as_str() == name)
}

fn valid_hook_events_display() -> String {
    EventTopic::ALL
        .iter()
        .copied()
        .filter(|&topic| is_hookable_topic(topic))
        .map(EventTopic::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, Clone)]
enum ScriptMutation {
    SetGain {
        target: String,
        gain_db: Decibels,
    },
    SetMute {
        target: String,
        action: ToggleAction,
    },
    SetSolo {
        target: String,
        action: ToggleAction,
    },
    SetMono {
        target: String,
        action: ToggleAction,
    },
    LoadProfile {
        name: String,
    },
}

struct BudgetState {
    origin: Instant,
    steps: AtomicUsize,
    /// Deadline expressed as nanoseconds since `origin`.
    deadline_ns: AtomicU64,
}

impl BudgetState {
    fn new() -> Self {
        let origin = Instant::now();
        let initial_ns = u64::try_from(CALLBACK_BUDGET.as_nanos()).unwrap_or(u64::MAX);
        Self {
            origin,
            steps: AtomicUsize::new(0),
            deadline_ns: AtomicU64::new(initial_ns),
        }
    }

    fn reset(&self, outer_deadline: Option<Instant>) {
        self.steps.store(0, Ordering::Relaxed);
        let cb_deadline = Instant::now() + CALLBACK_BUDGET;
        let effective = outer_deadline.map_or(cb_deadline, |d| d.min(cb_deadline));
        let rel_ns = effective.saturating_duration_since(self.origin).as_nanos();
        let ns = u64::try_from(rel_ns).unwrap_or(u64::MAX);
        self.deadline_ns.store(ns, Ordering::Release);
    }

    fn is_expired(&self) -> bool {
        let now_ns = u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        now_ns >= self.deadline_ns.load(Ordering::Acquire)
    }
}

struct RegisteredHook {
    event: String,
    callback: RegistryKey,
}

struct LoadedScript {
    name: String,
    path: PathBuf,
    lua: Option<Lua>,
    budget: Arc<BudgetState>,
    hooks: Vec<RegisteredHook>,
    mutations: Arc<Mutex<Vec<ScriptMutation>>>,
    last_error: Option<String>,
}

impl LoadedScript {
    fn info(&self) -> ScriptInfo {
        ScriptInfo {
            name: self.name.clone(),
            path: self.path.display().to_string(),
            loaded: self.lua.is_some(),
            hooks: self.hooks.iter().map(|h| h.event.clone()).collect(),
            last_error: self.last_error.clone(),
        }
    }
}

type SharedScript = Arc<Mutex<LoadedScript>>;

/// Manages sandboxed Luau automation scripts for `klangd`.
#[derive(Clone)]
pub(crate) struct ScriptHost {
    scripts_dir: PathBuf,
    scripts: Arc<Mutex<Vec<SharedScript>>>,
    hook_mask: Arc<AtomicU32>,
}

impl ScriptHost {
    /// Creates a new [`ScriptHost`] rooted at `scripts_dir` and loads discovered `.luau` scripts.
    pub(crate) fn new(scripts_dir: PathBuf) -> Self {
        let host = Self {
            scripts_dir,
            scripts: Arc::new(Mutex::new(Vec::new())),
            hook_mask: Arc::new(AtomicU32::new(0)),
        };
        drop(host.reload());
        host
    }

    /// Returns `true` if `method_name` belongs to the `scripts.*` namespace.
    pub(crate) fn handles_method(method_name: &str) -> bool {
        matches!(
            method_name,
            method::SCRIPTS_LIST
                | method::SCRIPTS_RELOAD
                | method::SCRIPTS_CHECK
                | method::SCRIPTS_TYPES
        )
    }

    /// Dispatches a `scripts.*` JSON-RPC request.
    pub(crate) async fn handle_request(&self, req: &RpcRequest) -> RpcResponse {
        match req.method.as_str() {
            method::SCRIPTS_LIST => {
                let host = self.clone();
                match run_blocking_limited(move || host.list()).await {
                    Ok(infos) => RpcResponse::from_serializable(req.id.clone(), &infos),
                    Err(err) => RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(
                            RpcErrorCode::INTERNAL_ERROR,
                            format!("script list task failed: {err}"),
                        ),
                    ),
                }
            }
            method::SCRIPTS_RELOAD => {
                let host = self.clone();
                match run_blocking_limited(move || host.reload()).await {
                    Ok(infos) => RpcResponse::from_serializable(req.id.clone(), &infos),
                    Err(err) => RpcResponse::err(
                        Some(req.id.clone()),
                        RpcError::new(
                            RpcErrorCode::INTERNAL_ERROR,
                            format!("script reload task failed: {err}"),
                        ),
                    ),
                }
            }
            method::SCRIPTS_CHECK => match req.parse_params::<ScriptCheckParams>() {
                Ok(parsed) => {
                    let host = self.clone();
                    match run_blocking_limited(move || host.check(&parsed)).await {
                        Ok(Ok(check_res)) => {
                            RpcResponse::from_serializable(req.id.clone(), &check_res)
                        }
                        Ok(Err(err)) => RpcResponse::err(Some(req.id.clone()), err),
                        Err(err) => RpcResponse::err(
                            Some(req.id.clone()),
                            RpcError::new(
                                RpcErrorCode::INTERNAL_ERROR,
                                format!("script check task failed: {err}"),
                            ),
                        ),
                    }
                }
                Err(err) => RpcResponse::err(Some(req.id.clone()), err),
            },
            method::SCRIPTS_TYPES => RpcResponse::from_serializable(
                req.id.clone(),
                &ScriptTypesResult {
                    filename: "klang.d.luau".to_owned(),
                    content: KLANG_LUAU_TYPES.to_owned(),
                },
            ),
            _ => RpcResponse::err(
                Some(req.id.clone()),
                RpcError::new(
                    RpcErrorCode::METHOD_NOT_FOUND,
                    format!("unknown script method {}", req.method),
                ),
            ),
        }
    }

    fn snapshot_scripts(&self) -> Vec<SharedScript> {
        self.scripts
            .lock()
            .map_or_default(|guard| guard.iter().map(Arc::clone).collect())
    }

    /// Lists all currently discovered scripts and their status.
    pub(crate) fn list(&self) -> Vec<ScriptInfo> {
        let mut infos = Vec::new();
        for slot in self.snapshot_scripts() {
            if let Ok(script) = slot.lock() {
                infos.push(script.info());
            }
        }
        infos
    }

    /// Re-scans `scripts_dir` and reloads all `.luau` scripts inside fresh sandboxes.
    pub(crate) fn reload(&self) -> Vec<ScriptInfo> {
        let paths = discover_luau_scripts(&self.scripts_dir);
        let loaded: Vec<LoadedScript> = paths.into_iter().map(load_script_file).collect();
        let mask = hook_mask_for(&loaded);
        let infos: Vec<ScriptInfo> = loaded.iter().map(LoadedScript::info).collect();
        let slots: Vec<SharedScript> = loaded
            .into_iter()
            .map(|script| Arc::new(Mutex::new(script)))
            .collect();
        if let Ok(mut guard) = self.scripts.lock() {
            *guard = slots;
            self.hook_mask.store(mask, Ordering::Release);
        }
        infos
    }

    /// Validates, lints, and dry-run loads a Luau script inside a fresh sandbox.
    ///
    /// When `params.path` is provided without inline `params.source`, the path is confined to
    /// `self.scripts_dir` and must be a regular, non-symlink file within `MAX_SCRIPT_BYTES`.
    pub(crate) fn check(&self, params: &ScriptCheckParams) -> Result<ScriptCheckResult, RpcError> {
        let (label, source) = match (&params.source, &params.path) {
            (Some(src), path) => {
                if u64::try_from(src.len()).unwrap_or(u64::MAX) > MAX_SCRIPT_BYTES {
                    return Err(RpcError::new(
                        RpcErrorCode::INVALID_PARAMS,
                        format!("script source exceeds {MAX_SCRIPT_BYTES} byte limit"),
                    ));
                }
                (
                    path.clone().unwrap_or_else(|| "<inline>.luau".to_owned()),
                    src.clone(),
                )
            }
            (None, Some(path)) => {
                let resolved = resolve_confined_script_path(&self.scripts_dir, Path::new(path))?;
                let raw = read_bounded_script_file(&resolved).map_err(|err| {
                    RpcError::new(
                        RpcErrorCode::INVALID_PARAMS,
                        format!("failed to read {path}: {err}"),
                    )
                })?;
                (path.clone(), raw)
            }
            (None, None) => {
                return Err(RpcError::new(
                    RpcErrorCode::INVALID_PARAMS,
                    "scripts.check requires `source` or `path`",
                ));
            }
        };

        Ok(check_luau_source(&label, &source))
    }

    fn has_hooks_for(&self, event: &EventNotification) -> bool {
        is_hookable_topic(event.topic)
            && (self.hook_mask.load(Ordering::Acquire) & event_topic_bit(event.topic)) != 0
    }

    /// Dispatches a daemon [`EventNotification`] to matching Luau hooks on a blocking worker
    /// thread and executes any queued mutations through `engine` with [`ClientSource::Script`].
    pub(crate) async fn dispatch_event(
        &self,
        event: &EventNotification,
        engine: &EngineHandle,
        events_tx: &broadcast::Sender<EventNotification>,
    ) {
        // Prevent recursion from script-originated mutations and undo/redo history replays.
        if event.source == ClientSource::Script
            || event.topic == EventTopic::History
            || is_undo_redo_payload(&event.payload)
            || !self.has_hooks_for(event)
        {
            return;
        }

        let host = self.clone();
        let event_owned = event.clone();
        let mutations =
            match run_blocking_limited(move || host.run_hooks_for_event(&event_owned)).await {
                Ok(mutations) => mutations,
                Err(err) => {
                    warn!(error = %err, "Luau event dispatch task failed");
                    Vec::new()
                }
            };

        for (idx, (script_name, mutation)) in mutations.into_iter().enumerate() {
            let req = mutation_to_request(idx, mutation);
            let method_name = req.method.clone();
            let outcome = engine.handle_request(ClientSource::Script, req).await;
            if let RpcOutcome::Error(err) = &outcome.response.outcome {
                warn!(
                    script = %script_name,
                    method = %method_name,
                    error = %err.message,
                    "Luau script mutation failed"
                );
            }
            for emitted in outcome.events {
                send_event_bounded(events_tx, emitted);
            }
        }
    }

    fn run_hooks_for_event(&self, event: &EventNotification) -> Vec<(String, ScriptMutation)> {
        let slots = self.snapshot_scripts();
        let event_deadline = Instant::now() + EVENT_TOTAL_BUDGET;
        let serialize_opts = SerializeOptions::new().serialize_none_to_null(false);
        let mut all_mutations = Vec::new();

        for slot in slots {
            if Instant::now() >= event_deadline {
                warn!("Luau event dispatch exceeded 100 ms total budget; skipping remaining hooks");
                break;
            }
            let Ok(mut script) = slot.lock() else {
                continue;
            };
            let Some(lua) = script.lua.take() else {
                continue;
            };
            let hooks = std::mem::take(&mut script.hooks);
            let mut script_had_error = false;
            for hook in &hooks {
                if !event_matches_hook(event, &hook.event) {
                    continue;
                }
                if Instant::now() >= event_deadline {
                    break;
                }
                if let Ok(mut q) = script.mutations.lock() {
                    q.clear();
                }
                script.budget.reset(Some(event_deadline));

                let call_res: LuaResult<()> = (|| {
                    let func: Function = lua.registry_value(&hook.callback)?;
                    let arg: Value = lua.to_value_with(event, serialize_opts)?;
                    func.call::<()>(arg)
                })();

                if let Err(err) = call_res {
                    warn!(script = %script.name, hook = %hook.event, error = %err, "Luau hook failed");
                    script.last_error = Some(err.to_string());
                    script_had_error = true;
                } else {
                    if !script_had_error {
                        script.last_error = None;
                    }
                    if let Ok(mut q) = script.mutations.lock() {
                        for m in q.drain(..) {
                            all_mutations.push((script.name.clone(), m));
                        }
                    }
                }
            }
            script.hooks = hooks;
            script.lua = Some(lua);
        }
        all_mutations
    }
}

fn hook_mask_for(loaded: &[LoadedScript]) -> u32 {
    let mut mask = 0_u32;
    for script in loaded {
        if script.lua.is_none() {
            continue;
        }
        for hook in &script.hooks {
            if let Some(topic) = EventTopic::ALL
                .iter()
                .copied()
                .find(|&topic| topic.as_str() == hook.event.as_str())
            {
                mask |= event_topic_bit(topic);
            }
        }
    }
    mask
}

fn event_topic_bit(topic: EventTopic) -> u32 {
    match topic {
        EventTopic::Graph => 1 << 0,
        EventTopic::Virtual => 1 << 1,
        EventTopic::Route => 1 << 2,
        EventTopic::Mixer => 1 << 3,
        EventTopic::Dsp => 1 << 4,
        EventTopic::Profile => 1 << 5,
        EventTopic::History => 1 << 6,
        EventTopic::Status => 1 << 7,
        EventTopic::Midi => 1 << 8,
        EventTopic::Services => 1 << 9,
    }
}

async fn run_blocking_limited<F, T>(f: F) -> Result<T, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permit = SCRIPT_BLOCKING_LIMIT
        .acquire()
        .await
        .map_err(|_err| "script blocking pool is closed".to_owned())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|err| format!("script task failed: {err}"))
}

fn is_undo_redo_payload(payload: &JsonValue) -> bool {
    payload.get("undo").is_some() || payload.get("redo").is_some()
}

fn resolve_confined_script_path(scripts_dir: &Path, requested: &Path) -> Result<PathBuf, RpcError> {
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        scripts_dir.join(requested)
    };
    let meta = fs::symlink_metadata(&candidate).map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("cannot inspect {}: {err}", requested.display()),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!(
                "script path {} must be a regular non-symlink file",
                requested.display()
            ),
        ));
    }
    let canon_dir = fs::canonicalize(scripts_dir).map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("scripts directory unavailable: {err}"),
        )
    })?;
    let canon_file = fs::canonicalize(&candidate).map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("cannot resolve {}: {err}", requested.display()),
        )
    })?;
    if !canon_file.starts_with(&canon_dir) {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!(
                "script path {} must reside inside {}",
                requested.display(),
                scripts_dir.display()
            ),
        ));
    }
    Ok(canon_file)
}

fn read_bounded_script_file(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("script must be a regular non-symlink file".to_owned());
    }
    if meta.len() > MAX_SCRIPT_BYTES {
        return Err(format!("script exceeds {MAX_SCRIPT_BYTES} byte limit"));
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut buf = String::new();
    file.take(MAX_SCRIPT_BYTES + 1)
        .read_to_string(&mut buf)
        .map_err(|e| e.to_string())?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > MAX_SCRIPT_BYTES {
        return Err(format!("script exceeds {MAX_SCRIPT_BYTES} byte limit"));
    }
    Ok(buf)
}

fn discover_luau_scripts(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            !p.is_symlink()
                && p.is_file()
                && p.extension().is_some_and(|ext| ext == "luau")
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".d.luau"))
        })
        .collect();
    paths.sort();
    paths
}

fn load_script_file(path: PathBuf) -> LoadedScript {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let budget = Arc::new(BudgetState::new());
    let mutations = Arc::new(Mutex::new(Vec::new()));

    let source = match read_bounded_script_file(&path) {
        Ok(s) => s,
        Err(err) => {
            return LoadedScript {
                name,
                path,
                lua: None,
                budget,
                hooks: Vec::new(),
                mutations,
                last_error: Some(format!("read error: {err}")),
            };
        }
    };

    let warnings = lint_luau_directives(&source);
    for w in warnings {
        warn!(script = %name, warning = %w, "Luau script lint warning");
    }

    match create_sandboxed_vm(&name, &source, &budget, Arc::clone(&mutations)) {
        Ok((lua, hooks)) => {
            info!(script = %name, hooks = hooks.len(), "loaded Luau automation script");
            LoadedScript {
                name,
                path,
                lua: Some(lua),
                budget,
                hooks,
                mutations,
                last_error: None,
            }
        }
        Err(err) => {
            warn!(script = %name, error = %err, "failed to load Luau automation script");
            LoadedScript {
                name,
                path,
                lua: None,
                budget,
                hooks: Vec::new(),
                mutations,
                last_error: Some(err),
            }
        }
    }
}

/// Runs static directive lint checks and a sandboxed dry-run compile/load on Luau `source`.
pub(crate) fn check_luau_source(label: &str, source: &str) -> ScriptCheckResult {
    let warnings = lint_luau_directives(source);
    let budget = Arc::new(BudgetState::new());
    let mutations = Arc::new(Mutex::new(Vec::new()));

    match create_sandboxed_vm(label, source, &budget, mutations) {
        Ok((_lua, hooks)) => ScriptCheckResult {
            ok: true,
            errors: Vec::new(),
            warnings,
            hooks: hooks.into_iter().map(|h| h.event).collect(),
        },
        Err(err) => ScriptCheckResult {
            ok: false,
            errors: vec![err],
            warnings,
            hooks: Vec::new(),
        },
    }
}

fn lint_luau_directives(source: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let first_lines: Vec<&str> = source.lines().take(5).map(str::trim).collect();
    if first_lines.contains(&"--!nocheck") {
        warnings.push("script uses `--!nocheck`; switch to `--!strict` for type safety".to_owned());
    } else if first_lines.contains(&"--!nonstrict") {
        warnings
            .push("script uses `--!nonstrict`; switch to `--!strict` for type safety".to_owned());
    } else if !first_lines.contains(&"--!strict") {
        warnings.push(
            "missing `--!strict` header on line 1 (recommended with klang.d.luau)".to_owned(),
        );
    }
    warnings
}

fn create_sandboxed_vm(
    script_name: &str,
    source: &str,
    budget: &Arc<BudgetState>,
    mutations: Arc<Mutex<Vec<ScriptMutation>>>,
) -> Result<(Lua, Vec<RegisteredHook>), String> {
    // Luau does not provide a `package` stdlib; still nil out `require` below so scripts cannot
    // load files from disk.
    let lua = Lua::new_with(StdLib::ALL_SAFE, LuaOptions::default())
        .map_err(|e| format!("VM init error: {e}"))?;
    lua.globals()
        .set("require", Value::Nil)
        .map_err(|e| format!("sandbox setup error: {e}"))?;
    lua.set_memory_limit(SCRIPT_MEMORY_LIMIT_BYTES)
        .map_err(|e| format!("memory limit error: {e}"))?;

    let interrupt_budget = Arc::clone(budget);
    lua.set_interrupt(move |_| {
        let steps = interrupt_budget.steps.fetch_add(1, Ordering::Relaxed);
        if steps >= MAX_VM_INTERRUPTS {
            return Err(mlua::Error::RuntimeError(
                "script exceeded execution step budget".to_owned(),
            ));
        }
        if steps.is_multiple_of(INTERRUPT_TIME_CHECK_INTERVAL) && interrupt_budget.is_expired() {
            return Err(mlua::Error::RuntimeError(
                "script exceeded execution time budget".to_owned(),
            ));
        }
        Ok(mlua::VmState::Continue)
    });

    let loading = Arc::new(AtomicBool::new(true));
    let hooks_acc: Arc<Mutex<Vec<RegisteredHook>>> = Arc::new(Mutex::new(Vec::new()));
    install_klang_api(
        &lua,
        script_name,
        Arc::clone(&loading),
        Arc::clone(&hooks_acc),
        mutations,
    )
    .map_err(|e| format!("API setup error: {e}"))?;

    // Freeze globals and standard libraries using Luau's built-in sandbox mode.
    lua.sandbox(true)
        .map_err(|e| format!("sandbox error: {e}"))?;

    budget.reset(None);
    let compiler = Compiler::new().set_optimization_level(1).set_debug_level(2);
    lua.load(source)
        .set_name(script_name)
        .set_compiler(compiler)
        .exec()
        .map_err(|e| e.to_string())?;
    loading.store(false, Ordering::Release);

    let hooks = hooks_acc
        .lock()
        .map_or_default(|mut g| std::mem::take(&mut *g));
    Ok((lua, hooks))
}

fn install_klang_api(
    lua: &Lua,
    script_name: &str,
    loading: Arc<AtomicBool>,
    hooks_acc: Arc<Mutex<Vec<RegisteredHook>>>,
    mutations: Arc<Mutex<Vec<ScriptMutation>>>,
) -> LuaResult<()> {
    let klang_tbl = lua.create_table()?;

    let load_on = Arc::clone(&loading);
    let on_fn = lua.create_function(move |lua, (event, callback): (String, Function)| {
        if !load_on.load(Ordering::Acquire) {
            return Err(mlua::Error::RuntimeError(
                "klang.on() must only be called at top-level load time".to_owned(),
            ));
        }
        if !is_valid_hook_event(&event) {
            return Err(mlua::Error::RuntimeError(format!(
                "unknown Klang event {event:?}; valid events: {}",
                valid_hook_events_display()
            )));
        }
        let key = lua.create_registry_value(callback)?;
        let mut guard = hooks_acc
            .lock()
            .map_err(|err| mlua::Error::RuntimeError(format!("hooks lock: {err}")))?;
        if guard.len() >= MAX_HOOKS_PER_SCRIPT {
            return Err(mlua::Error::RuntimeError(format!(
                "script exceeded {MAX_HOOKS_PER_SCRIPT} registered hooks"
            )));
        }
        guard.push(RegisteredHook {
            event,
            callback: key,
        });
        Ok(())
    })?;
    klang_tbl.set("on", on_fn)?;

    let m_gain = Arc::clone(&mutations);
    let l_gain = Arc::clone(&loading);
    klang_tbl.set(
        "set_gain",
        lua.create_function(move |_, (target, gain_db): (String, f32)| {
            let gain_db = Decibels::new(gain_db)
                .map_err(|err| mlua::Error::RuntimeError(format!("invalid gain_db: {err}")))?;
            push_mutation(
                &l_gain,
                &m_gain,
                ScriptMutation::SetGain { target, gain_db },
            )
        })?,
    )?;

    let m_mute = Arc::clone(&mutations);
    let l_mute = Arc::clone(&loading);
    klang_tbl.set(
        "set_mute",
        lua.create_function(move |_, (target, action): (String, String)| {
            let action = parse_toggle_action(&action)?;
            push_mutation(&l_mute, &m_mute, ScriptMutation::SetMute { target, action })
        })?,
    )?;

    let m_solo = Arc::clone(&mutations);
    let l_solo = Arc::clone(&loading);
    klang_tbl.set(
        "set_solo",
        lua.create_function(move |_, (target, action): (String, String)| {
            let action = parse_toggle_action(&action)?;
            push_mutation(&l_solo, &m_solo, ScriptMutation::SetSolo { target, action })
        })?,
    )?;

    let m_mono = Arc::clone(&mutations);
    let l_mono = Arc::clone(&loading);
    klang_tbl.set(
        "set_mono",
        lua.create_function(move |_, (target, action): (String, String)| {
            let action = parse_toggle_action(&action)?;
            push_mutation(&l_mono, &m_mono, ScriptMutation::SetMono { target, action })
        })?,
    )?;

    let m_profile = mutations;
    klang_tbl.set(
        "load_profile",
        lua.create_function(move |_, name: String| {
            if name.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "profile name must not be empty".to_owned(),
                ));
            }
            push_mutation(&loading, &m_profile, ScriptMutation::LoadProfile { name })
        })?,
    )?;

    let log_name = script_name.to_owned();
    klang_tbl.set("log", build_log_fn(lua, log_name)?)?;

    lua.globals().set("klang", klang_tbl)?;
    Ok(())
}

fn build_log_fn(lua: &Lua, log_name: String) -> LuaResult<Function> {
    lua.create_function(move |_, (level, msg): (String, String)| {
        let end = msg.floor_char_boundary(MAX_LOG_MSG_BYTES);
        let truncated = msg.get(..end).unwrap_or("");
        match level.as_str() {
            "debug" => debug!(script = %log_name, "{truncated}"),
            "info" => info!(script = %log_name, "{truncated}"),
            "warn" => warn!(script = %log_name, "{truncated}"),
            "error" => error!(script = %log_name, "{truncated}"),
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "invalid log level {other:?} (expected debug|info|warn|error)"
                )));
            }
        }
        Ok(())
    })
}

fn push_mutation(
    loading: &AtomicBool,
    queue: &Mutex<Vec<ScriptMutation>>,
    mutation: ScriptMutation,
) -> LuaResult<()> {
    if loading.load(Ordering::Acquire) {
        return Err(mlua::Error::RuntimeError(
            "klang mutations are only allowed inside klang.on() callbacks".to_owned(),
        ));
    }
    let mut guard = queue
        .lock()
        .map_err(|err| mlua::Error::RuntimeError(format!("mutation queue lock: {err}")))?;
    if guard.len() >= MAX_MUTATIONS_PER_CALLBACK {
        return Err(mlua::Error::RuntimeError(format!(
            "script exceeded {MAX_MUTATIONS_PER_CALLBACK} mutations per callback"
        )));
    }
    guard.push(mutation);
    Ok(())
}

fn parse_toggle_action(raw: &str) -> LuaResult<ToggleAction> {
    serde_json::from_value(JsonValue::String(raw.to_owned())).map_err(|err| {
        mlua::Error::RuntimeError(format!(
            "invalid toggle action {raw:?} (expected enable|disable|toggle): {err}"
        ))
    })
}

fn event_matches_hook(event: &EventNotification, hook_name: &str) -> bool {
    hook_name == event.topic.as_str()
}

fn mutation_to_request(idx: usize, mutation: ScriptMutation) -> RpcRequest {
    let id = RequestId::String(format!("script-{idx}"));
    match mutation {
        ScriptMutation::SetGain { target, gain_db } => RpcRequest::with_params(
            id,
            method::MIXER_SET_GAIN,
            serde_json::to_value(SetGainParams { target, gain_db }).ok(),
        ),
        ScriptMutation::SetMute { target, action } => RpcRequest::with_params(
            id,
            method::MIXER_SET_MUTE,
            serde_json::to_value(ToggleTargetParams { target, action }).ok(),
        ),
        ScriptMutation::SetSolo { target, action } => RpcRequest::with_params(
            id,
            method::MIXER_SET_SOLO,
            serde_json::to_value(ToggleTargetParams { target, action }).ok(),
        ),
        ScriptMutation::SetMono { target, action } => RpcRequest::with_params(
            id,
            method::MIXER_SET_MONO,
            serde_json::to_value(ToggleTargetParams { target, action }).ok(),
        ),
        ScriptMutation::LoadProfile { name } => RpcRequest::with_params(
            id,
            method::PROFILE_LOAD,
            serde_json::to_value(ProfileNameParams { name }).ok(),
        ),
    }
}

#[cfg(test)]
mod tests;
