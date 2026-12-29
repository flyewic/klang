//! Root CPUI application shell (`KlangApp`): client-side-decorated top bar, icon rail, active
//! view, global shortcuts, toast bar, and status bar.

use cpui::{App, IconName, Key, Shortcut, Theme, Ui};

use crate::midi::view_midi;
use crate::mixer::view_mixer;
use crate::patchbay::view_patchbay;
use crate::plugins::view_plugins;
use crate::settings::view_settings;
use crate::state::{ActiveView, StripDensity, UiCommand, UiState};
use crate::theme::KlangTheme;

/// Window decoration mode active for the current native window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowChrome {
    /// System title bar and borders (default in headless scenes).
    #[default]
    System,
    /// macOS integrated title bar: native traffic lights over Klang's top bar.
    Integrated,
    /// Client-side decorations: draggable themed top bar, custom window controls, and a 1 px
    /// outer border when unmaximized.
    ClientSide {
        /// Whether the desktop/compositor supports minimizing windows.
        minimize: bool,
    },
}

const NO_MINIMIZE_DESKTOPS: &[&str] = &[
    "hyprland",
    "niri",
    "sway",
    "i3",
    "river",
    "dwl",
    "bspwm",
    "xmonad",
    "qtile",
    "awesome",
    "herbstluftwm",
    "leftwm",
    "spectrwm",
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
    applied_theme: Option<std::sync::Arc<KlangTheme>>,
    shown_toast_seq: u64,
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
            shown_toast_seq: 0,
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
        if self
            .applied_theme
            .as_ref()
            .is_none_or(|applied| !std::sync::Arc::ptr_eq(applied, &self.state.theme))
        {
            ui.set_theme(self.state.theme.ui);
            self.applied_theme = Some(std::sync::Arc::clone(&self.state.theme));
        }
        sync_ui_zoom(self.state.ui_scale, ui);
        let toast_seq = self.state.toast_seq();
        if toast_seq != self.shown_toast_seq {
            match self.state.toast.as_deref() {
                Some(msg) => {
                    ui.toast(msg).key("klang-status").warning().persistent();
                }
                None => ui.close_toast("klang-status"),
            }
            self.shown_toast_seq = toast_seq;
        }

        handle_shortcuts(&mut self.state, ui);
        // The plugin list feeds the Plugins view and every add-effect menu.
        self.state.ensure_plugin_scan();
        self.state.ensure_fx_plugin_params();
        let theme = ui.theme();
        let maximized = ui.window_maximized();
        let show_outer_border =
            matches!(self.chrome, WindowChrome::ClientSide { .. }) && !maximized;

        let root = ui.column().fill().bg(theme.background);
        let root = if show_outer_border {
            let root = root.border(1, theme.border_strong);
            if cfg!(target_os = "linux") {
                root.rounded(8).overflow_hidden()
            } else {
                root
            }
        } else {
            root
        };

        root.children(|body| {
            render_top_bar(&mut self.state, self.chrome, &theme, body);
            body.separator();
            render_restart_banner(&mut self.state, &theme, body);
            body.row().fill().children(|main| {
                render_rail(&mut self.state, &theme, main);
                main.vertical_separator();
                if self.state.view != ActiveView::Mixer {
                    self.state.channel_picker.text_focused = false;
                }
                if self.state.view != ActiveView::Plugins {
                    self.state.plugins.search_focused = false;
                }
                if self.state.view != ActiveView::Settings {
                    self.state.settings_rule.text_focused = false;
                }
                if self.state.view != ActiveView::Midi {
                    self.state.midi_ui.label_focused = false;
                }
                match self.state.view {
                    ActiveView::Mixer => view_mixer(&mut self.state, main),
                    ActiveView::Patchbay => view_patchbay(&mut self.state, main),
                    ActiveView::Midi => view_midi(&mut self.state, main),
                    ActiveView::Plugins => view_plugins(&mut self.state, main),
                    ActiveView::Settings => view_settings(&mut self.state, main),
                }
            });
            body.separator();
            render_status_bar(&self.state, &theme, body);
        });
        crate::settings_transfer::render_transfer_report(&mut self.state, &theme, ui);
        sync_ui_zoom(self.state.ui_scale, ui);

        if let Some(hook) = &mut self.on_after_frame {
            hook(&mut self.state, ui);
        }
    }
}

fn sync_ui_zoom(scale: f32, ui: &mut Ui<'_>) {
    let clamped = crate::state::clamp_ui_scale(scale);
    if (ui.zoom() - clamped).abs() > 1e-4 {
        ui.set_zoom(clamped);
    }
}

fn handle_shortcuts(state: &mut UiState, ui: &Ui<'_>) {
    // A name field is being edited: Ctrl+Z and Esc belong to the text field.
    if state.editing_text() {
        return;
    }
    if ui.shortcut_pressed(Shortcut::command('z').shift())
        || ui.shortcut_pressed(Shortcut::command('y'))
    {
        state.push_command(UiCommand::Redo);
    } else if ui.shortcut_pressed(Shortcut::command('z')) || ui.key_pressed(Key::Undo) {
        state.push_command(UiCommand::Undo);
    }
    if ui.shortcut_pressed(Shortcut::command('='))
        || ui.shortcut_pressed(Shortcut::command('=').shift())
        || ui.shortcut_pressed(Shortcut::command('+'))
    {
        state.step_ui_scale_up();
    } else if ui.shortcut_pressed(Shortcut::command('-')) {
        state.step_ui_scale_down();
    } else if ui.shortcut_pressed(Shortcut::command('0')) {
        state.reset_ui_scale();
    }
    for (key, view) in [
        ('1', ActiveView::Mixer),
        ('2', ActiveView::Patchbay),
        ('3', ActiveView::Midi),
        ('4', ActiveView::Plugins),
        (',', ActiveView::Settings),
    ] {
        if ui.shortcut_pressed(Shortcut::command(key)) {
            state.view = view;
        }
    }
}

fn format_rate(hz: u32) -> String {
    if hz.is_multiple_of(1_000) {
        format!("{} kHz", hz / 1_000)
    } else {
        format!("{}.{} kHz", hz / 1_000, (hz % 1_000) / 100)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
}

#[expect(
    clippy::too_many_lines,
    reason = "one horizontal bar of related controls"
)]
fn render_top_bar(state: &mut UiState, chrome: WindowChrome, theme: &Theme, root: &mut Ui<'_>) {
    let mut commands = Vec::new();
    let mut next_density: Option<StripDensity> = None;
    let mut win_action: Option<WindowAction> = None;
    let maximized = root.window_maximized();
    let pad_l = if chrome == WindowChrome::Integrated {
        76
    } else {
        14
    };

    let bar = root
        .row()
        .w_fill()
        .h(40)
        .bg(theme.surface)
        .pl(pad_l)
        .pr(10)
        .items_center()
        .gap(10);
    let bar = if chrome == WindowChrome::System {
        bar
    } else {
        bar.drag_window()
    };

    bar.children(|ui| {
        ui.text("klang")
            .text_size(14)
            .font_semibold()
            .text_color(theme.foreground);

        let profile = state.active_profile.as_deref().unwrap_or("No profile");
        let trigger = ui
            .button(profile)
            .icon_end(IconName::ChevronDown)
            .ghost()
            .small()
            .tooltip("Switch profile")
            .response();
        ui.dropdown_menu(&trigger).children(|ui| {
            ui.menu_label("Profiles");
            for p in &state.profiles {
                let active = p.active || state.active_profile.as_deref() == Some(p.name.as_str());
                let item = ui.menu_item(&p.name);
                let item = if active {
                    item.icon(IconName::Check)
                } else {
                    item
                };
                if item.clicked() && !active {
                    commands.push(UiCommand::LoadProfile {
                        name: p.name.clone(),
                    });
                }
            }
            if let Some(active) = state.active_profile.clone() {
                ui.menu_separator();
                if ui
                    .menu_item(format!("Save “{active}”"))
                    .icon(IconName::Save)
                    .clicked()
                {
                    commands.push(UiCommand::SaveProfile { name: active });
                }
            }
        });

        ui.spacer();

        if state.view == ActiveView::Mixer {
            let mut density = state.density;
            if ui
                .segmented(&mut density)
                .aria_label("Strip density")
                .small()
                .children(|g| {
                    for d in [
                        StripDensity::Compact,
                        StripDensity::Standard,
                        StripDensity::Broadcast,
                    ] {
                        g.item(d, d.label());
                    }
                })
            {
                next_density = Some(density);
            }
        }

        let (status, color) = if state.connected {
            (
                format!("● {}", format_rate(state.sample_rate_hz)),
                theme.success,
            )
        } else {
            ("● offline".to_owned(), theme.danger)
        };
        ui.text(&status)
            .mono()
            .tabular_nums(true)
            .text_size(11)
            .text_color(color);

        for (label, icon, tip, cmd) in [
            ("Undo", IconName::Undo, "Undo · Ctrl+Z", UiCommand::Undo),
            (
                "Redo",
                IconName::Redo,
                "Redo · Ctrl+Shift+Z",
                UiCommand::Redo,
            ),
        ] {
            if ui
                .button(label)
                .icon(icon)
                .ghost()
                .small()
                .icon_only()
                .tooltip(tip)
                .clicked()
            {
                commands.push(cmd);
            }
        }

        if let WindowChrome::ClientSide { minimize } = chrome {
            win_action = render_window_controls(theme, WindowChrome::ClientSide { minimize }, ui);
        }
    });

    if let Some(d) = next_density {
        state.density = d;
    }
    match win_action {
        Some(WindowAction::Minimize) => root.minimize_window(),
        Some(WindowAction::ToggleMaximize) => root.set_window_maximized(!maximized),
        Some(WindowAction::Close) => root.request_close(),
        None => {}
    }
    for cmd in commands {
        state.push_command(cmd);
    }
}

fn render_window_controls(
    theme: &Theme,
    chrome: WindowChrome,
    ui: &mut Ui<'_>,
) -> Option<WindowAction> {
    let minimize = matches!(chrome, WindowChrome::ClientSide { minimize: true });
    let maximized = ui.window_maximized();
    let mut action = None;
    ui.column()
        .w(1)
        .h(16)
        .bg(theme.border_strong)
        .children(|_| {});
    ui.row().gap(4).items_center().children(|ui| {
        if minimize
            && ui
                .button("Minimize")
                .icon(IconName::Minus)
                .ghost()
                .small()
                .icon_only()
                .tab_stop(false)
                .tooltip("Minimize")
                .clicked()
        {
            action = Some(WindowAction::Minimize);
        }
        let (label, icon) = if maximized {
            ("Restore", IconName::WindowRestore)
        } else {
            ("Maximize", IconName::WindowMaximize)
        };
        if ui
            .button(label)
            .icon(icon)
            .ghost()
            .small()
            .icon_only()
            .tab_stop(false)
            .maximize_button()
            .tooltip(label)
            .clicked()
        {
            action = Some(WindowAction::ToggleMaximize);
        }
        if ui
            .button("Close")
            .icon(IconName::Close)
            .ghost()
            .small()
            .icon_only()
            .tab_stop(false)
            .tooltip("Close")
            .clicked()
        {
            action = Some(WindowAction::Close);
        }
    });
    action
}

fn render_rail(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let mut next_view: Option<ActiveView> = None;
    ui.column()
        .w(48)
        .h_fill()
        .bg(theme.surface)
        .py(8)
        .items_center()
        .gap(4)
        .children(|ui| {
            let mut rail_button = |rail: &mut Ui<'_>, view, label, icon, tip| {
                let btn = rail.button(label).icon(icon).icon_only().tooltip(tip);
                let btn = if state.view == view { btn } else { btn.ghost() };
                if btn.clicked() {
                    next_view = Some(view);
                }
            };
            for (view, label, icon, tip) in [
                (
                    ActiveView::Mixer,
                    "Mixer",
                    IconName::Volume,
                    "Mixer · Ctrl+1",
                ),
                (
                    ActiveView::Patchbay,
                    "Patchbay",
                    IconName::Diagram,
                    "Patchbay · Ctrl+2",
                ),
                (ActiveView::Midi, "MIDI", IconName::Music, "MIDI · Ctrl+3"),
                (
                    ActiveView::Plugins,
                    "Plugins",
                    IconName::Plug,
                    "Plugins · Ctrl+4",
                ),
            ] {
                rail_button(ui, view, label, icon, tip);
            }
            ui.spacer();
            rail_button(
                ui,
                ActiveView::Settings,
                "Settings",
                IconName::Gear,
                "Settings · Ctrl+,",
            );
        });
    if let Some(view) = next_view {
        state.view = view;
    }
}

/// Full-width bar under the top bar while an update needs a restart, dismissable per session.
fn render_restart_banner(state: &mut UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let Some(notice) = state.engine.banner() else {
        return;
    };
    let can_restart = state.connected && notice.engine_restart();
    let mut restart = false;
    let mut dismiss = false;
    ui.row()
        .w_fill()
        .px(14)
        .py(6)
        .gap(10)
        .items_center()
        .bg(theme.warning.alpha(0.12))
        .children(|ui| {
            ui.icon(IconName::Alert).size(14).text_color(theme.warning);
            ui.text(notice.message())
                .text_size(12)
                .truncate()
                .text_color(theme.foreground);
            ui.spacer();
            if notice.engine_restart()
                && ui
                    .button("Restart engine")
                    .icon(IconName::Refresh)
                    .small()
                    .disabled(!can_restart)
                    .tooltip("Audio drops for a moment while klangd restarts")
                    .clicked()
            {
                restart = true;
            }
            if ui
                .button("Dismiss")
                .icon(IconName::Close)
                .small()
                .ghost()
                .icon_only()
                .tooltip("Hide until Klang restarts")
                .clicked()
            {
                dismiss = true;
            }
        });
    ui.separator();
    if restart {
        state.push_command(UiCommand::RestartEngine);
    } else if dismiss {
        state.dismiss_restart_banner();
    }
}

fn render_status_bar(state: &UiState, theme: &Theme, ui: &mut Ui<'_>) {
    let (dot, conn) = if state.connected {
        (theme.success, format!("klangd {}", state.daemon_version))
    } else {
        (theme.danger, "klangd offline".to_owned())
    };
    let latency_tenths_ms =
        u64::from(state.quantum) * 10_000 / u64::from(state.sample_rate_hz.max(1));
    let left = format!(
        "{conn} · {} · {} frames · {}.{} ms · rev {}",
        format_rate(state.sample_rate_hz),
        state.quantum,
        latency_tenths_ms / 10,
        latency_tenths_ms % 10,
        state.revision.0,
    );
    let hints = match state.view {
        ActiveView::Mixer => "Drag apps between channels · double-click a name to rename",
        ActiveView::Patchbay => "Esc cancels · Delete unlinks the selected wire",
        ActiveView::Midi if state.midi.learning.is_some() => {
            "Move a control to bind it · Esc cancels MIDI Learn"
        }
        ActiveView::Midi => "Learn binds a moved control · double-click a name to rename",
        ActiveView::Plugins => "Pick a plugin, choose a chain, then Add to chain",
        ActiveView::Settings => "Ctrl+1 mixer · Ctrl+2 patchbay · Ctrl+3 MIDI · Ctrl+4 plugins",
    };
    ui.row()
        .w_fill()
        .h(24)
        .bg(theme.surface)
        .px(14)
        .items_center()
        .gap(8)
        .children(|ui| {
            ui.text("●").text_size(9).text_color(dot);
            ui.text(&left)
                .mono()
                .tabular_nums(true)
                .text_size(11)
                .truncate()
                .text_color(theme.muted_foreground);
            ui.spacer();
            ui.text(hints)
                .text_size(11)
                .truncate()
                .text_color(theme.muted_foreground.alpha(0.8));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_minimize_on_tiling_compositors() {
        assert!(!desktop_supports_minimize(|k| {
            (k == "HYPRLAND_INSTANCE_SIGNATURE").then(|| "abc".to_owned())
        }));
        assert!(!desktop_supports_minimize(|k| {
            (k == "XDG_CURRENT_DESKTOP").then(|| "niri".to_owned())
        }));
        assert!(desktop_supports_minimize(|k| {
            (k == "XDG_CURRENT_DESKTOP").then(|| "KDE".to_owned())
        }));
    }

    #[test]
    fn formats_fractional_sample_rates() {
        assert_eq!(format_rate(48_000), "48 kHz");
        assert_eq!(format_rate(44_100), "44.1 kHz");
    }
}
