//! `klang-gui`: thin CPUI desktop client for `klangd`.

#[global_allocator]
static GLOBAL: klang_alloc::MiMalloc = klang_alloc::MiMalloc;

mod bridge;
mod desktop;
mod desktop_apps;
mod local;

use std::io::Write as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Parser;
use cpui_desktop::{Acquired, SingleInstance};
use klang_protocol::{resolve_control_socket_path, resolve_telemetry_socket_path};
use klang_ui::{
    APP_ID, KlangApp, RecordOptions, SCENES, STORIES, SnapOptions, ThemeCatalog, UI_SCALE_DEFAULT,
    UI_SCALE_MAX, UI_SCALE_MIN, UiState, WindowChrome, builtin_theme_toml, record_story,
    render_scene,
};
use tracing::{info, warn};
use tracing_subscriber::{
    filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

use crate::bridge::GuiBridge;
use crate::desktop::{BackgroundSync, DesktopApp};
use crate::local::{LocalStore, ThemeWatcher};

/// Native CPUI desktop client for the `klangd` PipeWire audio daemon.
#[derive(Debug, Parser)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "clap CLI flag struct with independent boolean flags"
)]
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

    /// Theme ID: a built-in (`klang-dark`, `slate-dark`, `slate-light`, or the aliases `dark`
    /// and `light`) or a `<id>.toml` file from the themes directory. Defaults to the theme last
    /// picked in Settings.
    #[arg(long)]
    theme: Option<String>,

    /// Interface scale factor (`0.75..=2.0`, `1.0` = 100%), layered on display DPI. Overrides
    /// `gui.toml` for this session.
    #[arg(long, value_name = "FACTOR", conflicts_with = "record")]
    ui_scale: Option<f32>,

    /// Klang config directory for themes and `gui.toml` (defaults to `$XDG_CONFIG_HOME/klang`
    /// with `/etc/klang` as a read-only fallback; an explicit directory has no fallback).
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Print a built-in theme as TOML (a starting point for custom themes) and exit.
    #[arg(long, value_name = "ID")]
    print_theme: Option<String>,

    /// Launch with offline demo console data instead of connecting to `klangd`.
    #[arg(long)]
    demo: bool,

    /// Open another window even if klang-gui already runs for this `klangd` (by default a
    /// second launch brings the running window forward and exits).
    #[arg(long)]
    new_instance: bool,

    /// Start hidden in the system tray without opening the main window (opens the window if no
    /// tray host is available).
    #[arg(long)]
    hidden: bool,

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

/// Validates `--ui-scale` against the supported scale range.
fn validate_ui_scale(scale: f32) -> Result<f32> {
    if !scale.is_finite() || !(UI_SCALE_MIN..=UI_SCALE_MAX).contains(&scale) {
        bail!("--ui-scale must be in {UI_SCALE_MIN}..={UI_SCALE_MAX}");
    }
    Ok(scale)
}

/// Converts a `gui.toml` `ui_scale` (`f64`) into a clamped `f32`, ignoring non-finite values.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "clamped to UI_SCALE_MIN..=UI_SCALE_MAX before narrowing to f32"
)]
fn saved_ui_scale_to_f32(raw: f64) -> Option<f32> {
    raw.is_finite()
        .then(|| raw.clamp(f64::from(UI_SCALE_MIN), f64::from(UI_SCALE_MAX)) as f32)
}

/// Renders `scene` without a window: a PNG and tree snapshot, or with `--record` a story's
/// frames.
fn render_offline(args: &Args, scene: &str, themes: &ThemeCatalog, ui_scale: f32) -> Result<()> {
    if let Some(out) = args.record.as_deref() {
        if !args.scale.is_finite() || !(0.5..=4.0).contains(&args.scale) {
            bail!("--scale must be in 0.5..=4");
        }
        let (w, h) = record_story(&RecordOptions {
            story: scene,
            theme: args.theme.as_deref().unwrap_or("dark"),
            themes: Some(themes),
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
        theme: args.theme.as_deref().unwrap_or("dark"),
        themes: Some(themes),
        width: args.width,
        height: args.height,
        ui_scale,
        snap_path: args.snap.as_deref(),
        tree_path: args.tree.as_deref(),
    })?;
    Ok(())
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

fn sync_bridge_modes(bridge: &GuiBridge, ui_state: &UiState) {
    let telemetry = if ui_state.view == klang_ui::ActiveView::Mixer
        || (ui_state.view == klang_ui::ActiveView::Patchbay && ui_state.dsp_drawer_open)
        || (ui_state.view == klang_ui::ActiveView::Midi && !ui_state.midi.surfaces.is_empty())
    {
        bridge::TelemetryMode::Active
    } else {
        bridge::TelemetryMode::Paused
    };
    bridge.set_telemetry_mode(telemetry);
    let polling = if ui_state.view == klang_ui::ActiveView::Settings {
        bridge::MetricsPolling::Active
    } else {
        bridge::MetricsPolling::Paused
    };
    bridge.set_metrics_polling(polling);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Live,
    Demo,
}

fn initial_ui_state(
    mode: LaunchMode,
    cli_theme: Option<&str>,
    cli_ui_scale: Option<f32>,
    local: &LocalStore,
    themes: ThemeCatalog,
) -> UiState {
    let gui_state = local.gui_state();
    let mut state = match mode {
        LaunchMode::Demo => UiState::demo_console(),
        LaunchMode::Live => UiState::default(),
    };
    state.install_themes(themes);
    let preferred = cli_theme.or(gui_state.theme.as_deref());
    state.apply_startup_theme(preferred);
    let saved_scale = gui_state.ui_scale.and_then(saved_ui_scale_to_f32);
    if let Some(scale) = cli_ui_scale.or(saved_scale) {
        state.set_ui_scale(scale);
    }
    state.theme_dir = Some(local.theme_dir().display().to_string());
    if mode == LaunchMode::Live {
        state.installed_apps = desktop_apps::discover_installed_apps();
    }
    state.tray.enabled = gui_state.tray.unwrap_or(true);
    state
}

fn main() -> Result<()> {
    klang_alloc::tune_for_low_rss();
    init_tracing();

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

    if let Some(id) = args.print_theme.as_deref() {
        let Some(raw) = builtin_theme_toml(id) else {
            bail!("no built-in theme {id:?} (try klang-dark, slate-dark, or slate-light)");
        };
        std::io::stdout().lock().write_all(raw.as_bytes())?;
        return Ok(());
    }

    let cli_ui_scale = args.ui_scale.map(validate_ui_scale).transpose()?;

    let local = LocalStore::new(args.config_dir.clone());
    let themes = local.load_themes();

    if let Some(scene) = args.scene.as_deref() {
        return render_offline(
            &args,
            scene,
            &themes,
            cli_ui_scale.unwrap_or(UI_SCALE_DEFAULT),
        );
    }

    let control_socket = resolve_control_socket_path(args.socket);
    // Before anything opens a window: a second launch brings the running window forward.
    let instance = if args.new_instance {
        None
    } else {
        match claim_instance(&instance_id(
            (!args.demo).then_some(control_socket.as_path()),
        )) {
            ControlFlow::Continue(instance) => instance,
            ControlFlow::Break(()) => return Ok(()),
        }
    };

    let mode = if args.demo {
        LaunchMode::Demo
    } else {
        LaunchMode::Live
    };
    let state = initial_ui_state(mode, args.theme.as_deref(), cli_ui_scale, &local, themes);

    let theme_watcher = ThemeWatcher::spawn(local.theme_dir());
    let hook_local = local.clone();
    let (app, background): (KlangApp, BackgroundSync) = if args.demo {
        // Drain pending commands each frame in offline demo mode so they never accumulate.
        let app = KlangApp::new(state).with_after_frame_hook(Box::new(move |ui_state, ui| {
            drop(ui_state.drain_commands());
            let changed =
                theme_watcher.poll(&hook_local, ui_state, &ui.waker()) | hook_local.serve(ui_state);
            if changed {
                ui.waker().wake();
            }
        }));
        (app, Box::new(|ui_state, _| drop(ui_state.drain_commands())))
    } else {
        let telemetry_socket = resolve_telemetry_socket_path(args.telemetry_socket);
        let poll_bridge = GuiBridge::spawn(control_socket, telemetry_socket);
        let flush_bridge = poll_bridge.clone();
        let background_bridge = poll_bridge.clone();
        let app = KlangApp::new(state)
            .with_frame_hook(Box::new(move |ui_state, ui| {
                poll_bridge.poll_updates(ui_state, ui.waker());
            }))
            .with_after_frame_hook(Box::new(move |ui_state, ui| {
                sync_bridge_modes(&flush_bridge, ui_state);
                flush_bridge.flush_commands(ui_state);
                let changed = theme_watcher.poll(&hook_local, ui_state, &ui.waker())
                    | hook_local.serve(ui_state);
                if changed {
                    ui.waker().wake();
                }
            }));
        // With the window closed to the tray, menu picks still reach klangd and the menu
        // still follows its state.
        let background: BackgroundSync = Box::new(move |ui_state, waker| {
            background_bridge.set_telemetry_mode(bridge::TelemetryMode::Paused);
            background_bridge.set_metrics_polling(bridge::MetricsPolling::Paused);
            background_bridge.poll_updates(ui_state, waker.clone());
            background_bridge.flush_commands(ui_state);
        });
        (app, background)
    };

    let chrome = WindowChrome::detect();
    let mut desktop = DesktopApp::new(app, chrome, local, instance, background);
    if args.hidden {
        desktop = desktop.with_start_hidden();
        cpui::run_in_background(desktop.main_options(), desktop)?;
    } else {
        cpui::run(desktop.main_options(), desktop)?;
    }
    Ok(())
}

/// Makes this process the running instance `id`. Breaks when another one runs and took this
/// launch, so there is nothing left to do; continues with `None` when that cannot be told, so
/// we run anyway without the guarantee.
fn claim_instance(id: &str) -> ControlFlow<(), Option<SingleInstance>> {
    match SingleInstance::acquire(id) {
        Ok(Acquired::Held(instance)) => ControlFlow::Continue(Some(instance)),
        Ok(Acquired::Forwarded) => {
            info!("klang-gui is already running, brought it forward");
            ControlFlow::Break(())
        }
        Err(err) => {
            warn!(%err, "cannot tell whether klang-gui already runs, starting anyway");
            ControlFlow::Continue(None)
        }
    }
}

/// Names the running instance after the daemon it talks to (`None` for the offline demo), so a
/// GUI pointed at another `klangd` with `--socket`, or the demo, runs beside the usual one.
fn instance_id(control_socket: Option<&Path>) -> String {
    let Some(control_socket) = control_socket else {
        return format!("{APP_ID}.demo");
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in control_socket.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{APP_ID}.{hash:016x}")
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
        assert_eq!(args.theme.as_deref(), Some("slate-dark"));
        assert_eq!(args.scene.as_deref(), Some("mixer"));
    }

    #[test]
    fn instance_follows_the_daemon_socket() {
        let sock = Path::new("/run/user/1000/klang/control.sock");
        let usual = instance_id(Some(sock));
        assert_eq!(usual, instance_id(Some(sock)));
        assert_ne!(usual, instance_id(Some(Path::new("/tmp/other.sock"))));
        assert_eq!(instance_id(None), "dev.klang.Klang.demo");
        assert!(usual.starts_with("dev.klang.Klang."));
        assert!(
            Args::try_parse_from(["klang-gui", "--new-instance"])
                .unwrap()
                .new_instance
        );
        assert!(
            Args::try_parse_from(["klang-gui", "--hidden"])
                .unwrap()
                .hidden
        );
    }

    #[test]
    fn theme_and_config_dir_are_free_form() {
        let args = Args::try_parse_from([
            "klang-gui",
            "--theme",
            "ocean",
            "--config-dir",
            "/tmp/klang",
        ])
        .unwrap();
        assert_eq!(args.theme.as_deref(), Some("ocean"));
        assert_eq!(args.config_dir, Some(PathBuf::from("/tmp/klang")));
    }

    #[test]
    fn printed_builtin_themes_parse_as_user_themes() {
        for id in ["klang-dark", "slate-dark", "light"] {
            let raw = builtin_theme_toml(id).unwrap();
            klang_ui::ThemeFile::from_toml(raw)
                .unwrap()
                .validate()
                .unwrap();
        }
        assert!(builtin_theme_toml("nope").is_none());
    }

    #[test]
    fn parses_and_validates_ui_scale_flag_and_saved_value() {
        let args = Args::try_parse_from(["klang-gui", "--ui-scale", "1.5"]).unwrap();
        assert_eq!(args.ui_scale, Some(1.5));
        assert_eq!(validate_ui_scale(1.5).unwrap(), 1.5);
        assert_eq!(validate_ui_scale(UI_SCALE_MIN).unwrap(), UI_SCALE_MIN);
        assert_eq!(validate_ui_scale(UI_SCALE_MAX).unwrap(), UI_SCALE_MAX);

        assert!(validate_ui_scale(0.5).is_err());
        assert!(validate_ui_scale(2.5).is_err());
        assert!(validate_ui_scale(f32::NAN).is_err());
        assert!(validate_ui_scale(f32::INFINITY).is_err());

        assert_eq!(saved_ui_scale_to_f32(1.25), Some(1.25));
        assert_eq!(saved_ui_scale_to_f32(0.1), Some(UI_SCALE_MIN));
        assert_eq!(saved_ui_scale_to_f32(9.0), Some(UI_SCALE_MAX));
        assert_eq!(saved_ui_scale_to_f32(f64::NAN), None);

        // `--ui-scale` cannot be combined with `--record` (which uses `--scale` for pixel density).
        assert!(
            Args::try_parse_from([
                "klang-gui",
                "--scene",
                "midi-onboarding",
                "--record",
                "/tmp/out.rgba",
                "--ui-scale",
                "1.5",
            ])
            .is_err()
        );
    }

    #[test]
    fn initial_ui_state_prefers_cli_ui_scale_without_queueing_saves() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));

        // No `gui.toml` and no CLI override falls back to `UI_SCALE_DEFAULT` without saving.
        let default_state =
            initial_ui_state(LaunchMode::Demo, None, None, &local, local.load_themes());
        assert_eq!(default_state.ui_scale, UI_SCALE_DEFAULT);
        assert_eq!(default_state.local_requests, []);

        // Saved `gui.toml` scale is loaded when `--ui-scale` is absent.
        std::fs::write(dir.path().join("gui.toml"), "ui_scale = 1.25\n").unwrap();
        let saved_state =
            initial_ui_state(LaunchMode::Demo, None, None, &local, local.load_themes());
        assert_eq!(saved_state.ui_scale, 1.25);
        assert_eq!(saved_state.local_requests, []);

        // Explicit `--ui-scale` takes precedence over `gui.toml` and queues no save requests.
        let cli_state = initial_ui_state(
            LaunchMode::Demo,
            None,
            Some(1.75),
            &local,
            local.load_themes(),
        );
        assert_eq!(cli_state.ui_scale, 1.75);
        assert_eq!(cli_state.local_requests, []);
    }
}
