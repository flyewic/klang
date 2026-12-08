//! `klangd` — headless PipeWire audio routing and real-time DSP daemon.

mod server;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use klang_config::ConfigStore;
use klang_engine::KlangEngine;
use klang_protocol::default_control_socket_path;
use klang_pw::MockPipeWire;
use tokio::sync::oneshot;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let socket_path = std::env::var_os("KLANG_CONTROL_SOCKET")
        .filter(|v| !v.is_empty())
        .map_or_else(default_control_socket_path, PathBuf::from);
    let store = std::env::var_os("KLANG_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(ConfigStore::default_location, ConfigStore::new);

    let (proto, _cfg, _pw, rate, effects) = klang_engine::engine_banner();
    info!(
        protocol = proto,
        sample_rate = rate,
        effects,
        socket = %socket_path.display(),
        "starting klangd"
    );

    let engine = Arc::new(Mutex::new(KlangEngine::new(
        Box::new(MockPipeWire::seeded_desktop()),
        store,
    )));

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        if shutdown_tx.send(()).is_err() {
            // Server already exited.
        }
    });

    server::serve_control_socket(&socket_path, engine, shutdown_rx).await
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
