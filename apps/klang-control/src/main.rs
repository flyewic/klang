//! `klang-control`: optional external hardware/network control-surface daemon
//! (ALSA MIDI with soft-takeover pickup & MIDI Learn, OSC 1.0 UDP listener, and hotkey
//! dispatch via `--trigger <combo>`) speaking to `klangd` over `control.sock`.

mod config;
mod dispatch;
mod midi;
mod midi_service;
mod osc;

use std::collections::HashMap;
#[cfg(feature = "alsa-midi")]
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Parser;
use klang_client::{ClientConfig, KlangClient};
use klang_config::ConfigStore;
use klang_protocol::{ClientSource, default_control_socket_path};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

const ACTION_CHANNEL_CAPACITY: usize = 256;

use crate::config::{ConfigPresence, default_control_config_path, load_config};
use crate::dispatch::{ControlAction, GainCache, run_dispatcher, send_action};
use crate::midi::{PickupTracker, resolve_action};
use crate::midi_service::{MidiBackendMode, run_midi_service};

/// External MIDI, OSC, and hotkey control-surface bridge for `klangd`.
#[derive(Debug, Parser)]
#[command(
    name = "klang-control",
    version,
    about = "External MIDI/OSC/hotkey bridge for klangd"
)]
struct Args {
    /// Override `klangd` control socket path.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Path to `control.toml` mapping config (OSC and hotkeys).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Override Klang config directory (where `midi.toml` is stored).
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Override OSC UDP bind address (e.g. `127.0.0.1:9000`).
    #[arg(long)]
    osc_bind: Option<String>,

    /// Disable the OSC UDP listener.
    #[arg(long)]
    no_osc: bool,

    /// Disable ALSA MIDI sequencer input.
    #[arg(long)]
    no_midi: bool,

    /// MIDI Learn mode: print incoming MIDI CC/Note events and exit on Ctrl+C.
    #[arg(long)]
    learn: bool,

    /// Fire a configured `[[hotkeys]]` combo once and exit (ideal for Wayland/WM keybinds).
    #[arg(long)]
    trigger: Option<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let presence = if args.config.is_some() {
        ConfigPresence::Required
    } else {
        ConfigPresence::Optional
    };
    let config_path = args.config.unwrap_or_else(default_control_config_path);
    let cfg = load_config(&config_path, presence)?;
    let socket_path = resolve_socket_path(args.socket);

    if let Some(combo) = args.trigger.as_deref() {
        return fire_hotkey(&socket_path, &cfg.hotkeys, combo).await;
    }

    if args.learn && args.no_midi {
        bail!("--learn cannot be combined with --no-midi");
    }
    #[cfg(not(feature = "alsa-midi"))]
    if args.learn {
        bail!("--learn requires klang-control built with the `alsa-midi` feature");
    }

    let (action_tx, action_rx) = mpsc::channel::<ControlAction>(ACTION_CHANNEL_CAPACITY);
    let gain_cache = Arc::new(GainCache::default());

    if args.learn {
        #[cfg(feature = "alsa-midi")]
        {
            let (midi_tx, mut midi_rx) = mpsc::unbounded_channel();
            let _handle = midi::spawn_alsa_midi_listener(midi_tx)?;
            tokio::spawn(async move {
                while let Some(ev) = midi_rx.recv().await {
                    let mut out = std::io::stdout().lock();
                    drop(writeln!(out, "{}", ev.describe()));
                }
            });
            info!("MIDI Learn active: move a fader or press a pad (Ctrl+C to exit)");
            drop(tokio::signal::ctrl_c().await);
            return Ok(());
        }
        #[cfg(not(feature = "alsa-midi"))]
        unreachable!();
    }

    let (midi_shutdown_tx, midi_shutdown_rx) = oneshot::channel();
    let midi_task = if args.no_midi {
        drop(midi_shutdown_rx);
        None
    } else {
        let store = resolve_config_store(args.config_dir);
        let midi_sock = socket_path.clone();
        Some(tokio::spawn(async move {
            run_midi_service(midi_sock, store, MidiBackendMode::Live, midi_shutdown_rx).await;
        }))
    };

    if !args.no_osc && cfg.osc.enabled {
        let bind_addr = args.osc_bind.unwrap_or(cfg.osc.bind);
        let osc_tx = action_tx.clone();
        tokio::spawn(async move {
            if let Err(err) = osc::serve_osc(&bind_addr, osc_tx).await {
                warn!(error = %err, "OSC listener exited");
            }
        });
    }

    if !cfg.hotkeys.is_empty() {
        info!(
            count = cfg.hotkeys.len(),
            "loaded hotkey bindings (invoke via `klang-control --trigger <combo>`)"
        );
    }

    let dispatch_cache = Arc::clone(&gain_cache);
    tokio::select! {
        () = run_dispatcher(socket_path, action_rx, dispatch_cache) => {}
        _ = tokio::signal::ctrl_c() => {
            info!("klang-control shutting down");
        }
    }
    let _sent = midi_shutdown_tx.send(());
    if let Some(task) = midi_task {
        drop(task.await);
    }
    Ok(())
}

fn resolve_config_store(cli_dir: Option<PathBuf>) -> ConfigStore {
    let dir = cli_dir.filter(|p| !p.as_os_str().is_empty()).or_else(|| {
        std::env::var_os("KLANG_CONFIG_DIR")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    });
    match dir {
        Some(path) => ConfigStore::new(path),
        None => ConfigStore::default_location(),
    }
}

fn resolve_socket_path(cli_socket: Option<PathBuf>) -> PathBuf {
    cli_socket
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("KLANG_CONTROL_SOCKET")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        })
        .unwrap_or_else(default_control_socket_path)
}

async fn fire_hotkey(
    socket_path: &std::path::Path,
    hotkeys: &[config::HotkeyBinding],
    combo: &str,
) -> Result<()> {
    let Some(binding) = hotkeys.iter().find(|h| h.combo.eq_ignore_ascii_case(combo)) else {
        bail!("no hotkey binding found for {combo:?}");
    };
    let mut pickup = PickupTracker::default();
    let Some(action) = resolve_action(&binding.action, 1.0, None, &mut pickup, &HashMap::new())
    else {
        bail!("hotkey {combo:?} did not resolve to an executable action");
    };
    let cfg = ClientConfig::new(
        format!("klang-control/{}", env!("CARGO_PKG_VERSION")),
        ClientSource::Control,
    )
    .with_socket_path(socket_path.to_path_buf());
    let client = KlangClient::connect(cfg).await?;
    send_action(&client, action).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_control_cli_flags() {
        let args = Args::try_parse_from([
            "klang-control",
            "--socket",
            "/tmp/control.sock",
            "--osc-bind",
            "127.0.0.1:9005",
            "--no-midi",
            "--trigger",
            "Super+Shift+M",
        ])
        .unwrap();
        assert_eq!(args.socket, Some(PathBuf::from("/tmp/control.sock")));
        assert_eq!(args.osc_bind.as_deref(), Some("127.0.0.1:9005"));
        assert!(args.no_midi);
        assert_eq!(args.trigger.as_deref(), Some("Super+Shift+M"));
    }
}
