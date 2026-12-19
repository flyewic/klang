//! `klangd` headless PipeWire audio routing and real-time DSP daemon.

#[global_allocator]
static GLOBAL: klang_alloc::MiMalloc = klang_alloc::MiMalloc;

mod broker;
mod engine_actor;
mod lifecycle;
mod metrics;
mod plugins;
mod scripts;
mod server;
mod telemetry_server;

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use engine_actor::EngineHandle;
use klang_config::{ConfigStore, ResumeState};
use klang_engine::KlangEngine;
use klang_protocol::{
    ClientSource, EventNotification, EventTopic, RestartMode, Revision,
    resolve_control_socket_path, resolve_telemetry_socket_path,
};
use klang_pw::{MockPipeWire, PipeWireBackend, connect_or_mock_with_wake};
use lifecycle::{Lifecycle, Startup};
use tokio::sync::{broadcast, oneshot, watch};
use tokio::time::MissedTickBehavior;
use tracing::{debug, error, info, warn};
use tracing_subscriber::{
    filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

const LIVE_RECONCILE_INTERVAL: Duration = Duration::from_secs(1);

/// Headless PipeWire audio routing and real-time DSP daemon.
#[derive(Debug, Parser)]
#[command(name = "klangd", version, about = "Headless PipeWire audio daemon")]
struct Args {
    /// Override control socket path (defaults to `$KLANG_CONTROL_SOCKET` or
    /// `$XDG_RUNTIME_DIR/klang/control.sock`).
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Override telemetry socket path (defaults to `$KLANG_TELEMETRY_SOCKET` or
    /// `$XDG_RUNTIME_DIR/klang/telemetry.sock`).
    #[arg(long)]
    telemetry_socket: Option<PathBuf>,

    /// Override configuration directory (defaults to `$KLANG_CONFIG_DIR` or
    /// `$XDG_CONFIG_HOME/klang` with `/etc/klang` fallback).
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Load and reconcile a specific profile on startup instead of `default_profile`.
    #[arg(long)]
    profile: Option<String>,

    /// Force the in-memory mock PipeWire backend instead of connecting to live PipeWire.
    #[arg(long)]
    mock: bool,

    /// Host third-party CLAP/LV2 DSP plugins in isolated worker subprocesses so crashes or
    /// hangs bypass the plugin instead of taking down `klangd` (also via `KLANG_ISOLATE_PLUGINS=1`
    /// or `isolate_plugins = true` in `config.toml`).
    #[arg(long)]
    isolate_plugins: bool,

    /// Internal entry point for out-of-process DSP plugin workers.
    #[arg(long, hide = true, value_name = "SOCKET_PATH")]
    dsp_worker: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum PluginIsolation {
    InProcess,
    Isolated,
}

fn build_dsp_host(
    mode: PluginIsolation,
    store: &ConfigStore,
) -> Result<Arc<dyn klang_dsp::ExternalPluginHost>> {
    let isolate_plugins = matches!(mode, PluginIsolation::Isolated)
        || env_flag_enabled("KLANG_ISOLATE_PLUGINS")
        || match store.load_global() {
            Ok(global) => global.isolate_plugins,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to load global config for DSP plugin isolation mode; using default"
                );
                klang_config::GlobalConfig::default().isolate_plugins
            }
        };
    let selected_mode = if isolate_plugins {
        PluginIsolation::Isolated
    } else {
        PluginIsolation::InProcess
    };
    build_dsp_host_with(selected_mode, || {
        klang_plugin_host::IsolatedPluginHost::current_exe()
    })
}

fn build_dsp_host_with(
    mode: PluginIsolation,
    resolve_isolated: impl FnOnce() -> std::io::Result<klang_plugin_host::IsolatedPluginHost>,
) -> Result<Arc<dyn klang_dsp::ExternalPluginHost>> {
    if matches!(mode, PluginIsolation::Isolated) {
        let isolated = resolve_isolated().context(
            "DSP plugin isolation was requested but the isolated worker host could not be initialized",
        )?;
        info!("native CLAP/LV2 DSP plugin crash isolation enabled");
        return Ok(Arc::new(isolated));
    }
    Ok(Arc::new(klang_plugin_host::NativePluginHost::new()))
}

fn main() -> Result<ExitCode> {
    klang_alloc::tune_for_low_rss();
    let args = Args::parse();
    if let Some(worker_sock) = args.dsp_worker {
        klang_plugin_host::run_dsp_worker(&worker_sock).map_err(|msg| anyhow::anyhow!("{msg}"))?;
        return Ok(ExitCode::SUCCESS);
    }

    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(4)
        .enable_all()
        .build()
        .context("creating klangd tokio runtime")?
        .block_on(run_daemon(args))
}

#[expect(
    clippy::too_many_lines,
    reason = "top-level daemon startup and shutdown wiring"
)]
async fn run_daemon(args: Args) -> Result<ExitCode> {
    let filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|raw| raw.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(tracing::Level::INFO));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();

    let socket_path = resolve_control_socket_path(args.socket);
    let telemetry_socket_path = resolve_telemetry_socket_path(args.telemetry_socket);
    if socket_path == telemetry_socket_path {
        bail!(
            "control socket and telemetry socket must not point to the same path ({})",
            socket_path.display()
        );
    }
    let store = ConfigStore::from_env_or_default(args.config_dir);
    // Verify the runtime directory before trusting a hand-over file inside it.
    server::prepare_socket_dir(&socket_path)?;
    let resume = take_resume(&server::resume_path_for(&socket_path));

    let (graph_wake_tx, graph_wake_rx) = tokio::sync::mpsc::channel::<()>(1);
    let backend: Box<dyn PipeWireBackend> = if args.mock {
        drop(graph_wake_tx);
        Box::new(MockPipeWire::seeded_desktop())
    } else {
        connect_or_mock_with_wake(Some(Arc::new(move || {
            if graph_wake_tx.try_send(()).is_err() {
                // Already queued or daemon shutting down.
            }
        })))
    };

    let config_root = store.root().to_path_buf();
    let isolation = if args.isolate_plugins {
        PluginIsolation::Isolated
    } else {
        PluginIsolation::InProcess
    };
    let dsp_host = build_dsp_host(isolation, &store)?;
    let (engine, startup) = match resume {
        Some(resume) => {
            let (engine, restored) = KlangEngine::with_resume_state_and_host(
                backend,
                store,
                &resume,
                Arc::clone(&dsp_host),
            );
            if restored {
                info!(from_version = %resume.daemon_version, "restored live state from restart hand-over");
            }
            let startup = if restored {
                Startup::Resumed
            } else {
                Startup::Fresh
            };
            (engine, startup)
        }
        None => (
            build_engine(
                backend,
                store,
                args.profile.as_deref(),
                Arc::clone(&dsp_host),
            )?,
            Startup::Fresh,
        ),
    };
    let lifecycle = Lifecycle::new(startup);

    let is_live = engine.is_live();
    let active_profile = engine.active_profile().map(str::to_owned);
    let telemetry_hub = engine.telemetry_hub();
    let banner = klang_engine::engine_banner();
    info!(
        protocol = banner.protocol,
        sample_rate = banner.sample_rate_hz,
        effects = banner.builtin_effects,
        live_pipewire = is_live,
        config_dir = %config_root.display(),
        active_profile = active_profile.as_deref().unwrap_or("none"),
        socket = %socket_path.display(),
        telemetry_socket = %telemetry_socket_path.display(),
        "starting klangd"
    );

    let (engine, engine_thread) = EngineHandle::spawn(engine)?;

    let (shutdown_rx, telemetry_shutdown_tx, telemetry_shutdown_rx) =
        spawn_shutdown_channels(lifecycle.subscribe_restart());

    let plugins = plugins::PluginSupervisor::new(
        klang_config::default_plugin_search_dirs(),
        socket_path.clone(),
        telemetry_socket_path.clone(),
        config_root.clone(),
    );
    let scripts = scripts::ScriptHost::new(config_root.join("scripts"));

    let telemetry_task = tokio::spawn(async move {
        if let Err(err) = telemetry_server::serve_telemetry_socket(
            &telemetry_socket_path,
            telemetry_hub,
            telemetry_shutdown_rx,
        )
        .await
        {
            warn!(error = %err, "telemetry socket server exited with error");
        }
    });

    let (events_tx, _) = broadcast::channel::<EventNotification>(server::EVENT_BROADCAST_CAPACITY);
    let broker = broker::ServiceBroker::new(events_tx.clone());
    let reconcile_task = is_live.then(|| spawn_reconcile_task(engine.clone(), events_tx.clone()));
    let graph_wake_task = is_live.then(|| spawn_graph_wake_task(graph_wake_rx, events_tx.clone()));

    let result = server::serve_control_socket(
        &socket_path,
        server::ConnectionCtx {
            engine: engine.clone(),
            plugins,
            scripts,
            broker,
            dsp_host,
            events_tx,
            lifecycle: lifecycle.clone(),
        },
        shutdown_rx,
    )
    .await;
    if let Some(handle) = reconcile_task {
        handle.abort();
    }
    if let Some(handle) = graph_wake_task {
        handle.abort();
    }
    telemetry_shutdown_tx.send_replace(true);
    if tokio::time::timeout(Duration::from_secs(2), telemetry_task)
        .await
        .is_err()
    {
        warn!("telemetry socket server did not exit within timeout");
    }
    engine.shutdown().await;
    drop(engine);
    if let Err(err) = engine_thread.join() {
        warn!(?err, "klang-engine thread panicked on shutdown");
    }
    result?;
    Ok(match lifecycle.requested_restart() {
        None => ExitCode::SUCCESS,
        Some(RestartMode::Systemd) => {
            info!("exiting for systemd to restart the unit");
            ExitCode::from(lifecycle::RESTART_EXIT_CODE)
        }
        Some(RestartMode::Exec) => reexec(),
    })
}

/// Reads the restart hand-over, if a previous daemon left one. Problems are logged, never fatal.
fn take_resume(path: &Path) -> Option<ResumeState> {
    match klang_config::take_resume_state(path) {
        Ok(resume) => resume,
        Err(err) => {
            warn!(error = %err, "ignoring unusable restart hand-over");
            None
        }
    }
}

/// Replaces this process with the on-disk binary. Only returns if that fails.
fn reexec() -> ExitCode {
    let result = lifecycle::exec_target()
        .context("the klangd binary is gone from its install path")
        .and_then(|exe| -> Result<()> {
            info!(exe = %exe.display(), "re-executing klangd");
            let err = std::process::Command::new(&exe)
                .args(lifecycle::exec_args())
                .exec();
            Err(err).with_context(|| format!("executing {}", exe.display()))
        });
    if let Err(err) = result {
        error!(error = %format!("{err:#}"), "restart failed; start klangd again by hand");
    }
    ExitCode::FAILURE
}

fn build_engine(
    backend: Box<dyn PipeWireBackend>,
    store: ConfigStore,
    profile: Option<&str>,
    dsp_host: Arc<dyn klang_dsp::ExternalPluginHost>,
) -> Result<KlangEngine> {
    KlangEngine::with_startup_profile_and_host(backend, store, profile, dsp_host).map_err(|err| {
        let name = profile.unwrap_or("default");
        anyhow::anyhow!("failed to load startup profile {name:?}: {}", err.message)
    })
}

fn spawn_shutdown_channels(
    mut restart_rx: watch::Receiver<Option<RestartMode>>,
) -> (
    oneshot::Receiver<()>,
    watch::Sender<bool>,
    watch::Receiver<bool>,
) {
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (telemetry_shutdown_tx, telemetry_shutdown_rx) = watch::channel(false);
    let signal_telemetry_tx = telemetry_shutdown_tx.clone();
    tokio::spawn(async move {
        let restart_requested = async move {
            let requested = restart_rx.wait_for(Option::is_some).await.is_ok();
            if !requested {
                // Lifecycle dropped; fall back to waiting for a signal.
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = wait_for_shutdown_signal() => {}
            () = restart_requested => {}
        }
        if shutdown_tx.send(()).is_err() {
            // Control server already exited.
        }
        signal_telemetry_tx.send_replace(true);
    });
    (shutdown_rx, telemetry_shutdown_tx, telemetry_shutdown_rx)
}

fn spawn_graph_wake_task(
    mut wake_rx: tokio::sync::mpsc::Receiver<()>,
    events_tx: broadcast::Sender<EventNotification>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while wake_rx.recv().await.is_some() {
            // Coalesce bursts of PipeWire registry/props events into one graph notification.
            tokio::time::sleep(Duration::from_millis(50)).await;
            while wake_rx.try_recv().is_ok() {}
            drop(events_tx.send(EventNotification {
                revision: Revision(0),
                topic: EventTopic::Graph,
                source: ClientSource::Internal,
                payload: serde_json::json!({ "external": true }),
            }));
        }
    })
}

fn spawn_reconcile_task(
    reconcile_engine: EngineHandle,
    events_tx: broadcast::Sender<EventNotification>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(LIVE_RECONCILE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            match reconcile_engine.reconcile_streams().await {
                Ok((updated, events)) => {
                    for event in events {
                        drop(events_tx.send(event));
                    }
                    if updated > 0 {
                        debug!(updated, "auto-routed active streams");
                        drop(events_tx.send(EventNotification {
                            revision: Revision(0),
                            topic: EventTopic::Route,
                            source: ClientSource::Internal,
                            payload: serde_json::json!({
                                "action": "reconcile_streams",
                                "updated": updated,
                            }),
                        }));
                    }
                }
                Err(err) => {
                    warn!(error = %err.message, code = ?err.code, "periodic stream reconciliation failed");
                }
            }
        }
    })
}

fn env_flag_enabled(var: &str) -> bool {
    std::env::var(var).is_ok_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        drop(tokio::signal::ctrl_c().await);
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_cleanly() {
        let args = Args::try_parse_from([
            "klangd",
            "--socket",
            "/tmp/klang-test.sock",
            "--config-dir",
            "/tmp/klang-cfg",
            "--profile",
            "gaming",
            "--mock",
        ])
        .unwrap();

        assert_eq!(args.socket, Some(PathBuf::from("/tmp/klang-test.sock")));
        assert_eq!(args.config_dir, Some(PathBuf::from("/tmp/klang-cfg")));
        assert_eq!(args.profile.as_deref(), Some("gaming"));
        assert!(args.mock);
        assert!(!args.isolate_plugins);
        assert_eq!(args.dsp_worker, None);

        let isolated = Args::try_parse_from(["klangd", "--isolate-plugins"]).unwrap();
        assert!(isolated.isolate_plugins);

        let worker =
            Args::try_parse_from(["klangd", "--dsp-worker", "/tmp/dsp-worker.sock"]).unwrap();
        assert_eq!(
            worker.dsp_worker,
            Some(PathBuf::from("/tmp/dsp-worker.sock"))
        );
    }

    #[test]
    fn requested_isolation_fails_closed_when_worker_host_is_unavailable() {
        let err = build_dsp_host_with(PluginIsolation::Isolated, || {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "test executable unavailable",
            ))
        })
        .unwrap_err();
        assert!(
            err.to_string().contains("isolation was requested"),
            "{err:#}"
        );

        let _native = build_dsp_host_with(PluginIsolation::InProcess, || {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "must not be called",
            ))
        })
        .unwrap();
    }

    #[test]
    fn build_dsp_host_tolerates_malformed_global_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "not = [valid toml").unwrap();
        let store = ConfigStore::new(dir.path());
        let _host = build_dsp_host(PluginIsolation::InProcess, &store).unwrap();
    }
}
