//! CPU-rendered CPUI frontend components, themes, and headless visual test scenes for Klang.

mod channel_picker;
mod dsp_drawer;
mod engine;
mod floating;
mod headless;
mod midi;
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
    ActiveView, Fetch, FormatFilter, LocalRequest, PatchbayState, PluginKey, PluginLibrary,
    PluginUsage, PortGrouping, RenameDraft, StripDensity, UiCommand, UiState,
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
