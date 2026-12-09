//! Tier 2 sandboxed Luau automation script runtime for `klangd`.
//!
//! Runs strictly off the real-time audio thread (and off the Tokio control loop via
//! `spawn_blocking`). Each `.luau` script in `<config_root>/scripts/` executes inside
//! its own Luau sandbox (`StdLib::ALL_SAFE ^ StdLib::PACKAGE`, `require = nil`,
//! `lua.sandbox(true)`) with an 8 MiB memory ceiling, a 50 ms / 100k-interrupt
//! per-callback budget, a 100 ms per-event total budget, and typed `klang.*` bindings
//! documented by `klang.d.luau`.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use klang_protocol::{
    ClientSource, Decibels, EventNotification, EventTopic, ProfileNameParams, RequestId, RpcError,
    RpcErrorCode, RpcOutcome, RpcRequest, RpcResponse, ScriptCheckParams, ScriptCheckResult,
    ScriptInfo, ScriptTypesResult, SetGainParams, ToggleAction, ToggleTargetParams,
    methods::method,
};
use mlua::{
    Compiler, Function, Lua, LuaOptions, LuaSerdeExt as _, RegistryKey, Result as LuaResult,
    SerializeOptions, StdLib, Value,
};
use serde_json::Value as JsonValue;
use tokio::sync::broadcast;
use tracing::{debug, error, info, warn};

use crate::engine_actor::EngineHandle;

/// Canonical `klang.d.luau` type definition contents for `luau-lsp` and `--!strict`.
pub(crate) const KLANG_LUAU_TYPES: &str = include_str!("../assets/klang.d.luau");

const SCRIPT_MEMORY_LIMIT_BYTES: usize = 8 * 1024 * 1024;
const MAX_SCRIPT_BYTES: u64 = 256 * 1024;
const MAX_VM_INTERRUPTS: usize = 100_000;
const CALLBACK_BUDGET: Duration = Duration::from_millis(50);
const EVENT_TOTAL_BUDGET: Duration = Duration::from_millis(100);
const MAX_MUTATIONS_PER_CALLBACK: usize = 32;
const MAX_HOOKS_PER_SCRIPT: usize = 32;
const MAX_LOG_MSG_BYTES: usize = 512;

const VALID_EVENTS: &[&str] = &[
    "graph", "virtual", "route", "mixer", "dsp", "profile", "status",
];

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

/// Manages sandboxed Luau automation scripts for `klangd`.
#[derive(Clone)]
pub(crate) struct ScriptHost {
    scripts_dir: PathBuf,
    scripts: Arc<Mutex<Vec<LoadedScript>>>,
}

impl ScriptHost {
    /// Creates a new [`ScriptHost`] rooted at `scripts_dir` and loads discovered `.luau` scripts.
    pub(crate) fn new(scripts_dir: PathBuf) -> Self {
        let host = Self {
            scripts_dir,
            scripts: Arc::new(Mutex::new(Vec::new())),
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
        let params = req.params.clone().unwrap_or(JsonValue::Null);
        let res = match req.method.as_str() {
            method::SCRIPTS_LIST => to_json(self.list()),
            method::SCRIPTS_RELOAD => {
                let host = self.clone();
                match tokio::task::spawn_blocking(move || host.reload()).await {
                    Ok(infos) => to_json(infos),
                    Err(err) => Err(RpcError::new(
                        RpcErrorCode::INTERNAL_ERROR,
                        format!("script reload task failed: {err}"),
                    )),
                }
            }
            method::SCRIPTS_CHECK => match parse_params::<ScriptCheckParams>(params) {
                Ok(parsed) => {
                    let host = self.clone();
                    match tokio::task::spawn_blocking(move || host.check(&parsed)).await {
                        Ok(Ok(check_res)) => to_json(check_res),
                        Ok(Err(err)) => Err(err),
                        Err(err) => Err(RpcError::new(
                            RpcErrorCode::INTERNAL_ERROR,
                            format!("script check task failed: {err}"),
                        )),
                    }
                }
                Err(err) => Err(err),
            },
            method::SCRIPTS_TYPES => to_json(ScriptTypesResult {
                filename: "klang.d.luau".to_owned(),
                content: KLANG_LUAU_TYPES.to_owned(),
            }),
            _ => Err(RpcError::new(
                RpcErrorCode::METHOD_NOT_FOUND,
                format!("unknown script method {}", req.method),
            )),
        };

        match res {
            Ok(val) => RpcResponse {
                jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
                id: Some(req.id.clone()),
                outcome: RpcOutcome::Result(val),
            },
            Err(err) => RpcResponse::err(Some(req.id.clone()), err),
        }
    }

    /// Lists all currently discovered scripts and their status.
    pub(crate) fn list(&self) -> Vec<ScriptInfo> {
        self.scripts
            .lock()
            .map_or_default(|list| list.iter().map(LoadedScript::info).collect())
    }

    /// Re-scans `scripts_dir` and reloads all `.luau` scripts inside fresh sandboxes.
    pub(crate) fn reload(&self) -> Vec<ScriptInfo> {
        let paths = discover_luau_scripts(&self.scripts_dir);
        let loaded: Vec<LoadedScript> = paths.into_iter().map(load_script_file).collect();
        let infos: Vec<ScriptInfo> = loaded.iter().map(LoadedScript::info).collect();
        if let Ok(mut guard) = self.scripts.lock() {
            *guard = loaded;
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
        self.scripts.lock().is_ok_and(|guard| {
            guard.iter().any(|s| {
                s.lua.is_some() && s.hooks.iter().any(|h| event_matches_hook(event, &h.event))
            })
        })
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
        let mutations = tokio::task::spawn_blocking(move || host.run_hooks_for_event(&event_owned))
            .await
            .unwrap_or_default();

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
                drop(events_tx.send(emitted));
            }
        }
    }

    fn run_hooks_for_event(&self, event: &EventNotification) -> Vec<(String, ScriptMutation)> {
        let Ok(mut guard) = self.scripts.lock() else {
            return Vec::new();
        };
        let event_deadline = Instant::now() + EVENT_TOTAL_BUDGET;
        let serialize_opts = SerializeOptions::new().serialize_none_to_null(false);
        let mut all_mutations = Vec::new();

        for script in guard.iter_mut() {
            if Instant::now() >= event_deadline {
                warn!("Luau event dispatch exceeded 100 ms total budget; skipping remaining hooks");
                break;
            }
            let Some(lua) = &script.lua else {
                continue;
            };
            let mut script_had_error = false;
            for hook in &script.hooks {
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
        }
        all_mutations
    }
}

fn is_undo_redo_payload(payload: &JsonValue) -> bool {
    payload
        .get("action")
        .and_then(JsonValue::as_str)
        .is_some_and(|a| matches!(a, "undo" | "redo"))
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
    // Exclude StdLib::PACKAGE so `require` cannot read arbitrary files from disk.
    let safe_libs = StdLib::ALL_SAFE ^ StdLib::PACKAGE;
    let lua = Lua::new_with(safe_libs, LuaOptions::default())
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
        if steps.is_multiple_of(1024) && interrupt_budget.is_expired() {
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
        if !VALID_EVENTS.contains(&event.as_str()) {
            return Err(mlua::Error::RuntimeError(format!(
                "unknown Klang event {event:?}; valid events: {}",
                VALID_EVENTS.join(", ")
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
        let truncated = truncate_utf8(&msg, MAX_LOG_MSG_BYTES);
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
    match raw {
        "enable" => Ok(ToggleAction::Enable),
        "disable" => Ok(ToggleAction::Disable),
        "toggle" => Ok(ToggleAction::Toggle),
        other => Err(mlua::Error::RuntimeError(format!(
            "invalid toggle action {other:?} (expected enable|disable|toggle)"
        ))),
    }
}

fn event_matches_hook(event: &EventNotification, hook_name: &str) -> bool {
    let topic_name = match event.topic {
        EventTopic::Graph => "graph",
        EventTopic::Virtual => "virtual",
        EventTopic::Route => "route",
        EventTopic::Mixer => "mixer",
        EventTopic::Dsp => "dsp",
        EventTopic::Profile => "profile",
        EventTopic::History => "history",
        EventTopic::Status => "status",
        EventTopic::Midi => "midi",
        EventTopic::Services => "services",
    };
    hook_name == topic_name
}

fn mutation_to_request(idx: usize, mutation: ScriptMutation) -> RpcRequest {
    let id = RequestId::String(format!("script-{idx}"));
    match mutation {
        ScriptMutation::SetGain { target, gain_db } => RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id,
            method: method::MIXER_SET_GAIN.to_owned(),
            params: serde_json::to_value(SetGainParams { target, gain_db }).ok(),
        },
        ScriptMutation::SetMute { target, action } => RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id,
            method: method::MIXER_SET_MUTE.to_owned(),
            params: serde_json::to_value(ToggleTargetParams { target, action }).ok(),
        },
        ScriptMutation::SetSolo { target, action } => RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id,
            method: method::MIXER_SET_SOLO.to_owned(),
            params: serde_json::to_value(ToggleTargetParams { target, action }).ok(),
        },
        ScriptMutation::SetMono { target, action } => RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id,
            method: method::MIXER_SET_MONO.to_owned(),
            params: serde_json::to_value(ToggleTargetParams { target, action }).ok(),
        },
        ScriptMutation::LoadProfile { name } => RpcRequest {
            jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
            id,
            method: method::PROFILE_LOAD.to_owned(),
            params: serde_json::to_value(ProfileNameParams { name }).ok(),
        },
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

fn parse_params<T: serde::de::DeserializeOwned>(params: JsonValue) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|err| RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()))
}

fn to_json<T: serde::Serialize>(val: T) -> Result<JsonValue, RpcError> {
    serde_json::to_value(val)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
}

#[cfg(test)]
mod tests {
    use klang_protocol::Revision;

    use super::*;

    #[test]
    fn luau_strict_script_loads_and_dispatches_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("auto-duck.luau");
        fs::write(
            &script_path,
            r#"--!strict
klang.on("mixer", function(evt: any)
    klang.set_gain("music", -6.0)
    klang.set_mute("comms", "disable")
    klang.log("info", "ducked music on rev " .. tostring(evt.revision))
end)
"#,
        )
        .unwrap();

        // Also write a .d.luau file and confirm discovery skips it.
        fs::write(dir.path().join("klang.d.luau"), KLANG_LUAU_TYPES).unwrap();

        let host = ScriptHost::new(dir.path().to_path_buf());
        let list = host.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "auto-duck");
        assert!(list[0].loaded);
        assert_eq!(list[0].hooks, vec!["mixer"]);

        let evt = EventNotification {
            revision: Revision(42),
            topic: EventTopic::Mixer,
            source: ClientSource::Cli,
            payload: JsonValue::Null,
        };
        let mutations = host.run_hooks_for_event(&evt);
        assert_eq!(mutations.len(), 2);
        assert_eq!(mutations[0].0, "auto-duck");
        assert!(matches!(
            &mutations[0].1,
            ScriptMutation::SetGain { target, gain_db } if target == "music" && (gain_db.get() - (-6.0)).abs() < 1e-6
        ));
    }

    #[test]
    fn luau_sandbox_blocks_require_infinite_loops_and_top_level_mutations() {
        let req_res = check_luau_source("escape.luau", "--!strict\nrequire('../../etc/passwd')\n");
        assert!(!req_res.ok, "require must be blocked in sandbox");

        let top_mut = check_luau_source("top.luau", "--!strict\nklang.set_gain('music', -3.0)\n");
        assert!(!top_mut.ok, "top-level mutations must be rejected");

        let loop_res = check_luau_source("hang.luau", "while true do end");
        assert!(!loop_res.ok);
        assert_ne!(loop_res.errors, Vec::<String>::new());
        assert!(
            loop_res.warnings.iter().any(|w| w.contains("--!strict")),
            "expected missing --!strict warning"
        );

        let bad_hook = check_luau_source(
            "bad.luau",
            "--!strict\nklang.on(\"nonexistent.event\", function() end)\n",
        );
        assert!(!bad_hook.ok);
        assert_eq!(bad_hook.warnings, Vec::<String>::new());
    }

    #[test]
    fn klang_d_luau_matches_valid_events_and_client_sources() {
        for evt in VALID_EVENTS {
            assert!(
                KLANG_LUAU_TYPES.contains(&format!("\"{evt}\"")),
                "klang.d.luau missing event {evt:?}"
            );
        }
        assert!(
            !KLANG_LUAU_TYPES.contains("\"history\""),
            "klang.d.luau must not advertise skipped history topic"
        );
        let all_sources = [
            ClientSource::Cli,
            ClientSource::Agent,
            ClientSource::Gui,
            ClientSource::Control,
            ClientSource::Script,
            ClientSource::Internal,
        ];
        for src in all_sources {
            let encoded = serde_json::to_string(&src).unwrap();
            assert!(
                KLANG_LUAU_TYPES.contains(&encoded),
                "klang.d.luau missing ClientSource {encoded}"
            );
        }
    }

    #[test]
    fn scripts_check_confines_path_to_scripts_dir() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        fs::create_dir(&scripts_dir).unwrap();
        let inside = scripts_dir.join("ok.luau");
        fs::write(&inside, "--!strict\nklang.on('mixer', function() end)\n").unwrap();

        let outside = dir.path().join("outside.luau");
        fs::write(&outside, "--!strict\n").unwrap();

        let host = ScriptHost::new(scripts_dir);
        let ok = host
            .check(&ScriptCheckParams {
                path: Some("ok.luau".to_owned()),
                source: None,
            })
            .unwrap();
        assert!(ok.ok);

        let err = host.check(&ScriptCheckParams {
            path: Some(outside.display().to_string()),
            source: None,
        });
        assert!(
            err.is_err(),
            "scripts.check must reject paths outside scripts_dir"
        );

        let traversal = host.check(&ScriptCheckParams {
            path: Some("../outside.luau".to_owned()),
            source: None,
        });
        assert!(traversal.is_err(), "scripts.check must reject .. traversal");
    }

    #[test]
    fn enforces_max_mutations_and_blocks_klang_on_inside_callback() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("limits.luau"),
            r#"--!strict
klang.on("mixer", function()
    for i = 1, 40 do
        klang.set_gain("music", -3.0)
    end
end)
"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("nested_on.luau"),
            r#"--!strict
klang.on("mixer", function()
    klang.on("route", function() end)
end)
"#,
        )
        .unwrap();

        let host = ScriptHost::new(dir.path().to_path_buf());
        let evt = EventNotification {
            revision: Revision(1),
            topic: EventTopic::Mixer,
            source: ClientSource::Cli,
            payload: JsonValue::Null,
        };
        let mutations = host.run_hooks_for_event(&evt);
        assert_eq!(mutations.len(), 0);
        let infos = host.list();
        assert!(
            infos
                .iter()
                .find(|s| s.name == "limits")
                .and_then(|s| s.last_error.as_deref())
                .is_some_and(|e| e.contains("32 mutations")),
            "expected max mutations error"
        );
        assert!(
            infos
                .iter()
                .find(|s| s.name == "nested_on")
                .and_then(|s| s.last_error.as_deref())
                .is_some_and(|e| e.contains("top-level load time")),
            "expected klang.on inside callback error"
        );
    }

    #[tokio::test]
    async fn dispatch_event_executes_mutations_and_guards_recursion() {
        let dir = tempfile::tempdir().unwrap();
        let scripts_dir = dir.path().join("scripts");
        fs::create_dir(&scripts_dir).unwrap();
        fs::write(
            scripts_dir.join("mute_music.luau"),
            r#"--!strict
klang.on("mixer", function()
    klang.set_mute("music", "enable")
end)
"#,
        )
        .unwrap();

        let host = ScriptHost::new(scripts_dir);
        let store = klang_config::ConfigStore::new(dir.path().join("cfg"));
        let backend = Box::new(klang_pw::MockPipeWire::seeded_desktop());
        let mut engine = klang_engine::KlangEngine::new(backend, store);
        let create_req = RpcRequest::new(
            1_i64,
            method::VIRTUAL_CREATE,
            &serde_json::json!({
                "id": "music",
                "label": "Music",
                "kind": "sink"
            }),
        )
        .unwrap();
        assert!(matches!(
            engine
                .handle_request(ClientSource::Cli, &create_req)
                .response
                .outcome,
            RpcOutcome::Result(_)
        ));
        let (handle, thread) = EngineHandle::spawn(engine).unwrap();
        let (events_tx, mut events_rx) = broadcast::channel::<EventNotification>(16);

        // Script-originated event must be ignored (recursion guard).
        host.dispatch_event(
            &EventNotification {
                revision: Revision(1),
                topic: EventTopic::Mixer,
                source: ClientSource::Script,
                payload: JsonValue::Null,
            },
            &handle,
            &events_tx,
        )
        .await;
        assert!(events_rx.try_recv().is_err());

        // Undo/redo payload must be ignored.
        host.dispatch_event(
            &EventNotification {
                revision: Revision(2),
                topic: EventTopic::Mixer,
                source: ClientSource::Cli,
                payload: serde_json::json!({ "action": "undo" }),
            },
            &handle,
            &events_tx,
        )
        .await;
        assert!(events_rx.try_recv().is_err());

        // Normal CLI mixer event triggers script mutation with ClientSource::Script.
        host.dispatch_event(
            &EventNotification {
                revision: Revision(3),
                topic: EventTopic::Mixer,
                source: ClientSource::Cli,
                payload: JsonValue::Null,
            },
            &handle,
            &events_tx,
        )
        .await;
        let emitted = events_rx.try_recv().expect("expected script-emitted event");
        assert_eq!(emitted.source, ClientSource::Script);
        assert_eq!(emitted.topic, EventTopic::Mixer);

        handle.shutdown().await;
        drop(handle);
        thread.join().unwrap();
    }
}
