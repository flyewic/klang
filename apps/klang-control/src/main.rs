//! `klang-control`: optional external hardware/network control-surface daemon
//! (ALSA MIDI with soft-takeover pickup & MIDI Learn, OSC 1.0 UDP listener, and hotkey
//! dispatch via `--trigger <combo>`) speaking to `klangd` over `control.sock`.

#[global_allocator]
static GLOBAL: klang_alloc::MiMalloc = klang_alloc::MiMalloc;

mod config;
mod dispatch;
mod midi_service;
mod osc;

#[cfg(feature = "alsa-midi")]
use std::io::Write as _;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::Parser;
use klang_client::{ClientConfig, KlangClient};
use klang_config::ConfigStore;
use klang_protocol::{ClientSource, resolve_control_socket_path};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use tracing_subscriber::{
    filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

const ACTION_CHANNEL_CAPACITY: usize = 256;

use crate::config::{ConfigPresence, default_control_config_path, load_config};
use crate::dispatch::{ControlAction, run_dispatcher, send_action};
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

fn init_tracing() {
    let filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|raw| raw.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(tracing::Level::INFO));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    klang_alloc::tune_for_low_rss();
    init_tracing();

    let args = Args::parse();
    let presence = if args.config.is_some() {
        ConfigPresence::Required
    } else {
        ConfigPresence::Optional
    };
    let config_path = args.config.unwrap_or_else(default_control_config_path);
    let cfg = load_config(&config_path, presence)?;
    let socket_path = resolve_control_socket_path(args.socket);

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

    if args.learn {
        #[cfg(feature = "alsa-midi")]
        {
            use crate::midi_service::transport::{
                MidiTransportCommand, MidiTransportEvent, PortFilter, spawn_alsa_transport,
            };

            let (midi_tx, mut midi_rx) = mpsc::unbounded_channel();
            let (mut handle, _ports) = spawn_alsa_transport(PortFilter::All, midi_tx)
                .map_err(|msg| anyhow::anyhow!("{msg}"))?;
            let printer = tokio::spawn(async move {
                while let Some(ev) = midi_rx.recv().await {
                    if let MidiTransportEvent::Message {
                        port_name, message, ..
                    } = ev
                    {
                        let mut out = std::io::stdout().lock();
                        drop(writeln!(out, "[{port_name}] {}", message.describe()));
                    }
                }
            });
            info!("MIDI Learn active: move a fader or press a pad (Ctrl+C to exit)");
            drop(tokio::signal::ctrl_c().await);
            drop(handle.cmd_tx.send(MidiTransportCommand::Shutdown));
            if let Some(join) = handle.join.take() {
                drop(join.join());
            }
            printer.abort();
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
        let store = ConfigStore::from_env_or_default(args.config_dir);
        let midi_sock = socket_path.clone();
        Some(tokio::spawn(async move {
            run_midi_service(midi_sock, store, MidiBackendMode::Live, midi_shutdown_rx).await;
        }))
    };

    let osc_active = !args.no_osc && cfg.osc.enabled;
    if osc_active {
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

    if osc_active {
        tokio::select! {
            () = run_dispatcher(socket_path, action_rx) => {}
            _ = tokio::signal::ctrl_c() => {
                info!("klang-control shutting down");
            }
        }
    } else {
        drop(action_tx);
        drop(action_rx);
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("klang-control shutting down");
        }
    }
    let _sent = midi_shutdown_tx.send(());
    if let Some(task) = midi_task {
        drop(task.await);
    }
    Ok(())
}

async fn fire_hotkey(
    socket_path: &std::path::Path,
    hotkeys: &[config::HotkeyBinding],
    combo: &str,
) -> Result<()> {
    let Some(binding) = hotkeys.iter().find(|h| h.combo.eq_ignore_ascii_case(combo)) else {
        bail!("no hotkey binding found for {combo:?}");
    };
    let action = binding.action.to_action();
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
