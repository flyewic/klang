//! CPU-rendered CPUI frontend components, themes, and headless visual test scenes for Klang.

mod channel_picker;
mod dsp_drawer;
mod engine;
mod floating;
mod headless;
mod midi;
mod midi_layout;
mod midi_surface;
mod mixer;
mod patchbay;
mod plugins;
mod routing;
mod settings;
mod settings_transfer;
mod shell;
mod state;
mod story;
#[cfg(test)]
mod tests;
mod theme;
mod theme_file;
mod transfer;
mod widgets;

use cpui::Options;
use thiserror::Error;

pub use engine::{EngineState, RELEASES_URL, RestartNotice, RestartPhase, restart_notice};
pub use floating::{FloatingPane, PaneGeometry, PaneOutcome};
pub use headless::{SCENES, SceneFn, SnapOptions, TreeNode, dump_tree, render_scene};
pub use routing::{ChannelPickerState, InstalledApp, SettingsRuleDraft};
pub use shell::{FrameHook, KlangApp, WindowChrome};
pub use state::{
    ActiveView, Fetch, FormatFilter, LayoutPrefs, LocalRequest, NodeGroup, PatchbayState,
    PluginKey, PluginLibrary, PluginUsage, PortGrouping, RenameDraft, StripDensity, TrayPrefs,
    UI_SCALE_DEFAULT, UI_SCALE_MAX, UI_SCALE_MIN, UI_SCALE_PRESETS, UiCommand, UiState,
    clamp_ui_scale, ui_scale_percent,
};
pub use story::{RecordOptions, STORIES, record_story};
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

/// Desktop application ID: the `.desktop` file stem, Wayland `app_id`, and tray icon ID.
pub const APP_ID: &str = "dev.klang.Klang";
/// Main window size on first launch, in logical pixels.
pub const DEFAULT_WINDOW_SIZE: (u32, u32) = (1360, 860);
/// Smallest main window size, in logical pixels.
pub const MIN_WINDOW_SIZE: (u32, u32) = (820, 540);

/// Options for the main Klang window with `chrome` decorations, at the default size. The caller
/// adds a remembered size, position, or maximized state and runs it with the app built with the
/// same `chrome` ([`KlangApp::with_window_chrome`]).
pub fn window_options(chrome: WindowChrome) -> Options {
    let options = Options::new("Klang")
        .app_id(APP_ID)
        .size(DEFAULT_WINDOW_SIZE.0, DEFAULT_WINDOW_SIZE.1)
        .min_size(MIN_WINDOW_SIZE.0, MIN_WINDOW_SIZE.1)
        .themes(light_theme(), dark_theme());
    match chrome {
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
    }
}
