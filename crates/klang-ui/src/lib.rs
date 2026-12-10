//! CPU-rendered CPUI frontend components, themes, and headless visual test scenes for Klang.

mod dsp_drawer;
mod headless;
mod midi;
mod mixer;
mod patchbay;
mod plugins;
mod settings;
mod settings_transfer;
mod shell;
mod state;
mod theme;
mod theme_file;
mod transfer;
mod widgets;

use cpui::Options;
use thiserror::Error;

pub use headless::{SCENES, SceneFn, SnapOptions, TreeNode, dump_tree, render_scene};
pub use shell::{FrameHook, KlangApp, WindowChrome};
pub use state::{
    ActiveView, Fetch, FormatFilter, LocalRequest, PatchbayState, PluginKey, PluginLibrary,
    PluginUsage, PortGrouping, RenameDraft, StripDensity, UiCommand, UiState,
};
pub use theme::{
    DEFAULT_THEME_ID, KlangTheme, SignalPalette, ThemeCatalog, ThemeDiagnostic, ThemeSource,
    ThemeSourceFile, builtin_theme_toml, dark_theme, light_theme, theme_alias, theme_by_name,
};
pub use theme_file::{
    MAX_THEME_DEPTH, SignalColors, ThemeAppearance, ThemeChainError, ThemeColor, ThemeColors,
    ThemeFile, is_theme_id, resolve_theme_chain,
};
pub use transfer::{
    ChainEdit, DEFAULT_EASYEFFECTS_PROFILE, MigrateOptions, ProfileCreateDraft, ProfileImportDraft,
    ReportSection, ReportTone, TransferCommand, TransferOp, TransferReport, TransferResult,
    TransferState,
};

/// Typed error returned by `klang-ui` window and headless rendering operations.
#[derive(Debug, Error)]
pub enum UiError {
    /// Native CPUI window or offscreen surface error.
    #[error("CPUI error: {0}")]
    Cpui(String),
    /// Requested headless scene name is not registered.
    #[error("unknown headless scene {0:?}")]
    UnknownScene(String),
    /// Requested theme is neither built in nor loaded.
    #[error("unknown theme {0:?}")]
    UnknownTheme(String),
    /// Surface dimensions are non-finite or outside supported bounds.
    #[error("invalid surface dimensions: {0}")]
    InvalidDimensions(String),
    /// Filesystem I/O failure while exporting snapshots or trees.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization failure while exporting the accessibility tree.
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    /// PNG encoding failure while exporting a headless snapshot.
    #[error("PNG encoding error: {0}")]
    Png(#[from] png::EncodingError),
}

/// Convenience result alias for `klang-ui`.
pub type Result<T> = std::result::Result<T, UiError>;

/// Launches the live Klang CPUI desktop window.
///
/// # Errors
/// Returns [`UiError::Cpui`] if CPUI fails to initialize the native window or fonts.
pub fn run_window(app: KlangApp) -> Result<()> {
    let chrome = WindowChrome::detect();
    let app = app.with_window_chrome(chrome);
    let options = Options::new("Klang")
        .app_id("dev.klang.Klang")
        .size(1360, 860)
        .min_size(820, 540)
        .themes(light_theme(), dark_theme());
    let options = match chrome {
        WindowChrome::System => options,
        WindowChrome::Integrated => options.integrated_title_bar(true),
        WindowChrome::ClientSide { .. } => {
            let options = options.decorations(false);
            if cfg!(target_os = "linux") {
                options.transparent(true)
            } else {
                options
            }
        }
    };

    cpui::run(options, app).map_err(|err| UiError::Cpui(err.to_string()))
}

#[cfg(test)]
mod tests {
    use cpui::{Context, Offscreen};

    use super::*;

    #[test]
    fn renders_mixer_scene_headlessly_with_zero_idle_repaint() {
        let mut app = KlangApp::new(UiState::demo_console());
        let mut target = Offscreen::new(1280.0, 820.0, 1.0).unwrap();
        let mut ctx = Context::new(dark_theme());

        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        let idle = ctx.frame(&mut target, &mut app);

        assert!(!idle.repaint && idle.damaged < 1.0);
        let tree = dump_tree(&ctx);
        assert!(
            tree.iter()
                .any(|n| n.label.as_deref() == Some("Desktop gain"))
        );
        assert!(
            tree.iter()
                .any(|n| n.label.as_deref() == Some("Headphones gain"))
        );
        assert!(
            tree.iter()
                .any(|n| n.label.as_deref() == Some("Route Desktop to Headphones"))
        );
    }

    #[test]
    fn renders_all_registered_scenes_and_exports_png_and_tree() {
        let dir = tempfile::tempdir().unwrap();
        for &(scene, _) in SCENES {
            let png = dir.path().join(format!("{scene}.png"));
            let tree = dir.path().join(format!("{scene}.json"));
            render_scene(&SnapOptions {
                scene,
                theme: "dark",
                themes: None,
                width: 1024.0,
                height: 680.0,
                snap_path: Some(&png),
                tree_path: Some(&tree),
            })
            .unwrap();
            assert!(png.metadata().unwrap().len() > 100);
            assert!(tree.metadata().unwrap().len() > 100);
        }

        // Verify dark, slate-dark, and light themes actually render distinct pixels.
        let light_png = dir.path().join("mixer_light.png");
        let slate_png = dir.path().join("mixer_slate.png");
        render_scene(&SnapOptions {
            scene: "mixer",
            theme: "light",
            themes: None,
            width: 1024.0,
            height: 680.0,
            snap_path: Some(&light_png),
            tree_path: None,
        })
        .unwrap();
        render_scene(&SnapOptions {
            scene: "mixer",
            theme: "slate-dark",
            themes: None,
            width: 1024.0,
            height: 680.0,
            snap_path: Some(&slate_png),
            tree_path: None,
        })
        .unwrap();
        let dark_bytes = std::fs::read(dir.path().join("mixer.png")).unwrap();
        let light_bytes = std::fs::read(&light_png).unwrap();
        let slate_bytes = std::fs::read(&slate_png).unwrap();
        assert_ne!(dark_bytes, light_bytes, "light theme must differ from dark");
        assert_ne!(
            dark_bytes, slate_bytes,
            "slate-dark theme must differ from dark"
        );
    }

    #[test]
    fn settings_offers_backup_profile_import_and_easyeffects_migration() {
        let mut state = UiState::demo_console();
        state.view = ActiveView::Settings;
        state.demo_easyeffects();
        let mut app = KlangApp::new(state);
        let mut target = Offscreen::new(1280.0, 2400.0, 1.0).unwrap();
        let mut ctx = Context::new(dark_theme());
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        let tree = dump_tree(&ctx);
        let has = |label: &str| tree.iter().any(|n| n.label.as_deref() == Some(label));
        for label in [
            "Export…",
            "Import…",
            "Export streaming",
            "Import mode",
            "Apply Bass Boost to",
            "Migration profile name",
            "Save effect presets",
            "Migrate",
        ] {
            assert!(has(label), "missing {label:?}");
        }
    }

    #[test]
    fn patchbay_effects_show_effect_nodes_eq_canvas_and_controls() {
        let mut state = UiState::demo_console();
        state.select_virtual_for_dsp("desktop");
        state.view = ActiveView::Patchbay;
        let mut app = KlangApp::new(state);
        let mut target = Offscreen::new(1280.0, 820.0, 1.0).unwrap();
        let mut ctx = Context::new(dark_theme());
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        let tree = dump_tree(&ctx);
        assert!(
            tree.iter()
                .any(|n| n.label.as_deref() == Some("Parametric EQ response"))
        );
        assert!(
            tree.iter()
                .any(|n| n.label.as_deref() == Some("Close effects"))
        );
        // The chain is drawn as effect nodes in the graph.
        assert!(
            tree.iter()
                .any(|n| n.label.as_deref() == Some("Param EQ effect"))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn client_side_chrome_renders_transparent_rounded_corners_on_linux() {
        let mut app = KlangApp::new(UiState::demo_console())
            .with_window_chrome(WindowChrome::ClientSide { minimize: true });
        let mut target = Offscreen::new_transparent(820.0, 540.0, 1.0).unwrap();
        let mut ctx = Context::new(dark_theme());
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        let snap = target.snapshot();
        let w = usize::try_from(snap.width).unwrap();
        let h = usize::try_from(snap.height).unwrap();
        let alpha = |x: usize, y: usize| snap.pixels[y * w + x].to_be_bytes()[0];
        assert_eq!(alpha(0, 0), 0, "top-left corner should be transparent");
        assert_eq!(alpha(w - 1, 0), 0, "top-right corner should be transparent");
        assert_eq!(
            alpha(0, h - 1),
            0,
            "bottom-left corner should be transparent"
        );
        assert_eq!(
            alpha(w - 1, h - 1),
            0,
            "bottom-right corner should be transparent"
        );
        assert_eq!(alpha(w / 2, h / 2), 255, "window interior should be opaque");
    }
}
