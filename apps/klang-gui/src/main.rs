//! `klang-gui`: thin CPUI desktop client for `klangd`.

mod bridge;

use std::io::Write as _;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, ValueEnum};
use klang_protocol::{default_control_socket_path, default_telemetry_socket_path};
use klang_ui::{
    KlangApp, RecordOptions, SCENES, STORIES, SnapOptions, ThemeMode, UiState, record_story,
    render_scene, run_window,
};
use tracing_subscriber::EnvFilter;

use crate::bridge::GuiBridge;

/// Selectable CLI theme argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ThemeArg {
    /// Default Dark Discord theme.
    Dark,
    /// Precision Slate dark theme.
    SlateDark,
    /// Precision Slate light theme.
    Light,
}

impl ThemeArg {
    const fn to_mode(self) -> ThemeMode {
        match self {
            Self::Dark => ThemeMode::DarkDiscord,
            Self::SlateDark => ThemeMode::SlateDark,
            Self::Light => ThemeMode::SlateLight,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::SlateDark => "slate-dark",
            Self::Light => "light",
        }
    }
}

/// Native CPUI desktop client for the `klangd` PipeWire audio daemon.
#[derive(Debug, Parser)]
#[command(name = "klang-gui", version, about = "Klang desktop audio console")]
struct Args {
    /// Override control socket path (defaults to `$KLANG_CONTROL_SOCKET` or
    /// `$XDG_RUNTIME_DIR/klang/control.sock`).
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Override telemetry socket path (defaults to `$KLANG_TELEMETRY_SOCKET` or
    /// `$XDG_RUNTIME_DIR/klang/telemetry.sock`).
    #[arg(long)]
    telemetry_socket: Option<PathBuf>,

    /// Initial theme (`dark`, `slate-dark`, or `light`).
    #[arg(long, value_enum, default_value_t = ThemeArg::Dark)]
    theme: ThemeArg,

    /// Launch with offline demo console data instead of connecting to `klangd`.
    #[arg(long)]
    demo: bool,

    /// List built-in headless visual test scenes and exit.
    #[arg(long)]
    list_scenes: bool,

    /// Render a deterministic headless scene instead of opening a window.
    #[arg(long)]
    scene: Option<String>,

    /// Output PNG path when rendering with `--scene`.
    #[arg(long, requires = "scene")]
    snap: Option<PathBuf>,

    /// Output AccessKit JSON tree path when rendering with `--scene`.
    #[arg(long, requires = "scene")]
    tree: Option<PathBuf>,

    /// Record a scripted story (e.g. `midi-onboarding`) given by `--scene` as raw RGBA frames
    /// to this path (a file, FIFO, or `/dev/stdout`) for `ffmpeg -f rawvideo -pix_fmt rgba`.
    #[arg(long, requires = "scene")]
    record: Option<PathBuf>,

    /// Frames per second for `--record`.
    #[arg(long, default_value_t = 30)]
    fps: u32,

    /// Pixel density for `--record` (the frame size is width × height × scale).
    #[arg(long, default_value_t = 1.5)]
    scale: f32,

    /// Logical width for headless `--scene` rendering.
    #[arg(long, default_value_t = 1280.0)]
    width: f32,

    /// Logical height for headless `--scene` rendering.
    #[arg(long, default_value_t = 820.0)]
    height: f32,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();

    if args.list_scenes {
        let mut out = std::io::stdout().lock();
        for &(name, _) in SCENES {
            writeln!(out, "{name}")?;
        }
        for name in STORIES {
            writeln!(out, "{name} (story: use with --record)")?;
        }
        return Ok(());
    }

    if let Some(scene) = args.scene.as_deref() {
        if !args.width.is_finite()
            || !(64.0..=8192.0).contains(&args.width)
            || !args.height.is_finite()
            || !(64.0..=8192.0).contains(&args.height)
        {
            bail!("--width and --height must be finite numbers in 64..=8192");
        }
        if let Some(out) = args.record.as_deref() {
            if !args.scale.is_finite() || !(0.5..=4.0).contains(&args.scale) {
                bail!("--scale must be in 0.5..=4");
            }
            let (w, h) = record_story(&RecordOptions {
                story: scene,
                theme: args.theme.as_str(),
                width: args.width,
                height: args.height,
                scale: args.scale,
                fps: args.fps,
                out,
            })?;
            writeln!(
                std::io::stderr().lock(),
                "recorded {w}x{h} rgba at {} fps",
                args.fps
            )?;
            return Ok(());
        }
        render_scene(&SnapOptions {
            scene,
            theme: args.theme.as_str(),
            width: args.width,
            height: args.height,
            snap_path: args.snap.as_deref(),
            tree_path: args.tree.as_deref(),
        })?;
        return Ok(());
    }

    let mut state = if args.demo {
        UiState::demo_console()
    } else {
        UiState::default()
    };
    state.theme_mode = args.theme.to_mode();

    let app = if args.demo {
        // Drain pending commands each frame in offline demo mode so they never accumulate.
        KlangApp::new(state).with_after_frame_hook(Box::new(|ui_state, _ui| {
            drop(ui_state.drain_commands());
        }))
    } else {
        let control_socket = resolve_path(
            args.socket,
            "KLANG_CONTROL_SOCKET",
            default_control_socket_path,
        );
        let telemetry_socket = resolve_path(
            args.telemetry_socket,
            "KLANG_TELEMETRY_SOCKET",
            default_telemetry_socket_path,
        );
        let poll_bridge = GuiBridge::spawn(control_socket, telemetry_socket);
        let flush_bridge = poll_bridge.clone();
        KlangApp::new(state)
            .with_frame_hook(Box::new(move |ui_state, ui| {
                poll_bridge.poll_updates(ui_state, ui.waker());
            }))
            .with_after_frame_hook(Box::new(move |ui_state, _ui| {
                flush_bridge.flush_commands(ui_state);
            }))
    };

    run_window(app)?;
    Ok(())
}

fn resolve_path(cli: Option<PathBuf>, env_key: &str, default: fn() -> PathBuf) -> PathBuf {
    cli.filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os(env_key)
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        })
        .unwrap_or_else(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gui_cli_flags() {
        let args = Args::try_parse_from([
            "klang-gui",
            "--socket",
            "/tmp/control.sock",
            "--telemetry-socket",
            "/tmp/telemetry.sock",
            "--theme",
            "slate-dark",
            "--scene",
            "mixer",
        ])
        .unwrap();

        assert_eq!(args.socket, Some(PathBuf::from("/tmp/control.sock")));
        assert_eq!(
            args.telemetry_socket,
            Some(PathBuf::from("/tmp/telemetry.sock"))
        );
        assert_eq!(args.theme.to_mode(), ThemeMode::SlateDark);
        assert_eq!(args.scene.as_deref(), Some("mixer"));
    }

    #[test]
    fn rejects_unknown_theme_value() {
        assert!(Args::try_parse_from(["klang-gui", "--theme", "invalid"]).is_err());
    }
}
