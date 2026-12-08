//! Root CPUI application shell (`KlangApp`): top bar, navigation rail, active view,
//! global shortcuts, and status/toast bar.

use cpui::{App, Key, Shortcut, Sizing, Theme, Ui};

use crate::mixer::view_mixer;
use crate::patchbay::view_patchbay;
use crate::settings::view_settings;
use crate::state::{ActiveView, UiCommand, UiState};
use crate::theme::{ThemeMode, theme_for_mode};
use crate::widgets::{PillTone, pill};

/// Window decoration mode active for the current native window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowChrome {
    /// System title bar and borders (default in headless scenes).
    #[default]
    System,
    /// Integrated title bar.
    Integrated,
    /// Client-side decorations with custom window controls.
    ClientSide {
        /// Whether the desktop/compositor supports minimizing windows.
        minimize: bool,
    },
}

const NO_MINIMIZE_DESKTOPS: &[&str] = &[
    "hyprland", "niri", "sway", "i3", "river", "dwl", "bspwm", "xmonad", "qtile", "awesome",
];

const NO_MINIMIZE_ENV_VARS: &[&str] = &[
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "SWAYSOCK",
    "I3SOCK",
];

impl WindowChrome {
    /// Detects the appropriate custom-chrome mode for the current platform and desktop session.
    pub fn detect() -> Self {
        if cfg!(target_os = "macos") {
            Self::Integrated
        } else {
            Self::ClientSide {
                minimize: desktop_supports_minimize(|k| std::env::var(k).ok()),
            }
        }
    }
}

fn desktop_supports_minimize(env: impl Fn(&str) -> Option<String>) -> bool {
    for var in NO_MINIMIZE_ENV_VARS {
        if env(var).is_some_and(|v| !v.is_empty()) {
            return false;
        }
    }
    for var in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"] {
        if let Some(val) = env(var) {
            for token in val.split([':', ',']) {
                let name = token.trim().to_ascii_lowercase();
                if NO_MINIMIZE_DESKTOPS.contains(&name.as_str()) {
                    return false;
                }
            }
        }
    }
    true
}

/// Optional frame hook invoked once per CPUI frame so `klang-gui` can poll async socket
/// updates and drain outbound [`UiCommand`]s without blocking rendering.
pub type FrameHook = Box<dyn FnMut(&mut UiState, &mut Ui<'_>)>;

/// Top-level CPUI application hosting [`UiState`].
pub struct KlangApp {
    /// Pure protocol-backed UI state.
    pub state: UiState,
    chrome: WindowChrome,
    applied_theme: Option<ThemeMode>,
    on_frame: Option<FrameHook>,
    on_after_frame: Option<FrameHook>,
}

impl std::fmt::Debug for KlangApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KlangApp")
            .field("state", &self.state)
            .field("chrome", &self.chrome)
            .finish_non_exhaustive()
    }
}

impl KlangApp {
    /// Creates a new CPUI application shell from `state`.
    pub fn new(state: UiState) -> Self {
        Self {
            state,
            chrome: WindowChrome::System,
            applied_theme: None,
            on_frame: None,
            on_after_frame: None,
        }
    }

    /// Configures the native window decoration mode.
    #[must_use]
    pub const fn with_window_chrome(mut self, chrome: WindowChrome) -> Self {
        self.chrome = chrome;
        self
    }

    /// Registers a pre-frame callback used by `klang-gui` to apply incoming daemon updates.
    #[must_use]
    pub fn with_frame_hook(mut self, hook: FrameHook) -> Self {
        self.on_frame = Some(hook);
        self
    }

    /// Registers a post-frame callback used by `klang-gui` to flush commands on the same frame.
    #[must_use]
    pub fn with_after_frame_hook(mut self, hook: FrameHook) -> Self {
        self.on_after_frame = Some(hook);
        self
    }
}

impl App for KlangApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if let Some(hook) = &mut self.on_frame {
            hook(&mut self.state, ui);
        }
        if self.applied_theme != Some(self.state.theme_mode) {
            ui.set_theme(theme_for_mode(self.state.theme_mode));
            self.applied_theme = Some(self.state.theme_mode);
        }

        handle_shortcuts(&mut self.state, ui);
        let theme = ui.theme();
        let maximized = ui.window_maximized();
        let show_outer_border =
            matches!(self.chrome, WindowChrome::ClientSide { .. }) && !maximized;

        let root = ui.column().fill().bg(theme.background);
        let root = if show_outer_border {
            root.border(1, theme.border_strong)
        } else {
            root
        };

        root.children(|body| {
            render_top_bar(&mut self.state, self.chrome, &theme, body);

            body.row().fill().children(|main| {
                render_rail(&mut self.state, &theme, main);

                match self.state.view {
                    ActiveView::Mixer => view_mixer(&mut self.state, main),
                    ActiveView::Patchbay => view_patchbay(&mut self.state, main),
                    ActiveView::Settings => view_settings(&mut self.state, main),
                }
            });

            if let Some(toast) = self.state.toast.clone() {
                body.row()
                    .w_fill()
                    .px(12)
                    .py(6)
                    .bg(theme.surface)
                    .border(1, theme.border)
                    .children(|bar| {
                        bar.text(&toast).text_size(11).text_color(theme.warning);
                    });
            }
        });

        if let Some(hook) = &mut self.on_after_frame {
            hook(&mut self.state, ui);
        }
    }
}

fn handle_shortcuts(state: &mut UiState, ui: &Ui<'_>) {
    if ui.shortcut_pressed(Shortcut::command('z').shift())
        || ui.shortcut_pressed(Shortcut::command('y'))
    {
        state.push_command(UiCommand::Redo);
    } else if ui.shortcut_pressed(Shortcut::command('z')) || ui.key_pressed(Key::Undo) {
        state.push_command(UiCommand::Undo);
    }
}

fn render_top_bar(state: &mut UiState, chrome: WindowChrome, theme: &Theme, ui: &mut Ui<'_>) {
    let mut commands = Vec::new();
    let maximized = ui.window_maximized();
    let mut win_minimize = false;
    let mut win_toggle_max = false;
    let mut win_close = false;
    let profile_label = state
        .active_profile
        .as_deref()
        .unwrap_or("No Profile")
        .to_owned();
    let rate_text = if state.sample_rate_hz.is_multiple_of(1_000) {
        format!("{} kHz", state.sample_rate_hz / 1_000)
    } else {
        format!("{:.1} kHz", f64::from(state.sample_rate_hz) / 1_000.0)
    };
    let status_text = if state.connected {
        format!("{rate_text} / {} · rev {}", state.quantum, state.revision.0)
    } else {
        "Disconnected".to_owned()
    };
    let status_color = if state.connected {
        theme.success
    } else {
        theme.danger
    };

    let bar_row = ui
        .row()
        .w_fill()
        .h(38)
        .px(12)
        .gap(8)
        .bg(theme.surface)
        .border(1, theme.border);
    let bar_row = if matches!(chrome, WindowChrome::ClientSide { .. }) {
        bar_row.drag_window()
    } else {
        bar_row
    };
    bar_row.children(|bar| {
        bar.text("KLANG").text_size(13).text_color(theme.foreground);
        bar.text(&profile_label)
            .text_size(11)
            .text_color(theme.muted_foreground);

        if pill(bar, "Undo", "Undo last action", PillTone::Neutral, 48) {
            commands.push(UiCommand::Undo);
        }
        if pill(bar, "Redo", "Redo action", PillTone::Neutral, 48) {
            commands.push(UiCommand::Redo);
        }

        bar.spacer();
        bar.text(&status_text)
            .text_size(11)
            .text_color(status_color);

        if let WindowChrome::ClientSide { minimize } = chrome {
            if minimize && pill(bar, "–", "Minimize window", PillTone::Neutral, 26) {
                win_minimize = true;
            }
            if pill(bar, "□", "Maximize window", PillTone::Neutral, 26) {
                win_toggle_max = true;
            }
            if pill(bar, "×", "Close window", PillTone::Danger, 26) {
                win_close = true;
            }
        }
    });

    if win_minimize {
        ui.minimize_window();
    }
    if win_toggle_max {
        ui.set_window_maximized(!maximized);
    }
    if win_close {
        ui.close_window();
    }
    for cmd in commands {
        state.push_command(cmd);
    }
}

fn render_rail(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    ui.column()
        .w(84)
        .h_fill()
        .p(8)
        .gap(6)
        .bg(theme.surface)
        .border(1, theme.border)
        .children(|rail| {
            for (label, view) in [
                ("Mixer", ActiveView::Mixer),
                ("Patchbay", ActiveView::Patchbay),
                ("Settings", ActiveView::Settings),
            ] {
                let tone = if state.view == view {
                    PillTone::Accent
                } else {
                    PillTone::Neutral
                };
                if pill(rail, label, label, tone, Sizing::FILL) {
                    state.view = view;
                }
            }
        });
}
