//! Desktop integration around [`KlangApp`]: one running instance, a tray icon that keeps Klang
//! running with its window closed, and the main window's size and place between runs.

use std::collections::BTreeSet;
use std::ffi::OsString;

use cpui::{App, AppControl, Bitmap, Frame, Options, Rect, Ui, Waker, Window};
use cpui_desktop::{SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu};
use klang_config::WindowGeometry;
use klang_ui::{
    APP_ID, KlangApp, LayoutPrefs, MIN_WINDOW_SIZE, UiCommand, UiState, WindowChrome,
    window_options,
};
use tracing::{info, warn};

use crate::local::LocalStore;

/// Largest remembered window side, in logical pixels. Anything bigger in `gui.toml` is a typo.
const MAX_WINDOW_SIDE: u32 = 16_384;
/// Tray icon, the 64 px hicolor app icon.
const TRAY_ICON_PNG: &[u8] =
    include_bytes!("../../../assets/icons/hicolor/64x64/apps/dev.klang.Klang.png");

const MENU_SHOW: &str = "show";
const MENU_QUIT: &str = "quit";
const MENU_PROFILE: &str = "profile:";
const MENU_MUTE: &str = "mute:";

/// Applies daemon updates and sends queued commands while no window draws frames.
pub(crate) type BackgroundSync = Box<dyn FnMut(&mut UiState, &Waker)>;

/// Startup state for `klang-gui --hidden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HiddenStart {
    /// Normal launch, or the user explicitly toggled the tray preference in Settings.
    Off,
    /// `--hidden` was passed; first `update` still needs to open the window if no tray host exists.
    PendingFallback,
    /// `--hidden` session running in the tray; keeps the tray active even when `gui.toml` has
    /// `tray = false` without mutating `state.tray.enabled`.
    ActiveInTray,
}

/// [`KlangApp`] plus what the desktop offers beyond its window.
pub(crate) struct DesktopApp {
    app: KlangApp,
    chrome: WindowChrome,
    local: LocalStore,
    instance: Option<SingleInstance>,
    background: BackgroundSync,
    tray: Option<Tray>,
    /// Whether creating the tray was tried for the current preference.
    tray_tried: bool,
    /// What the tray menu shows now, to rebuild it only when that changes.
    tray_view: Option<TrayView>,
    /// Waker that runs [`App::update`], kept so a frame can ask for the tray to be made.
    update_waker: Option<Waker>,
    /// Size and place of the main window as last seen in a frame, unmaximized.
    geometry: Option<WindowGeometry>,
    /// Whether the first frame still has to check the restored place is on a screen.
    check_restored_place: bool,
    /// Layout as last written to `gui.toml`.
    saved_layout: LayoutPrefs,
    /// Patchbay groups as last written to `gui.toml`.
    saved_groups: Vec<(String, Vec<String>)>,
    /// Folded effect chains as last written to `gui.toml`.
    saved_folded: BTreeSet<String>,
    /// State for `--hidden` tray startup and session-only tray override.
    hidden_start: HiddenStart,
    /// Last observed `state.tray.enabled` value so an explicit Settings toggle clears `ActiveInTray`.
    last_tray_pref: bool,
}

impl DesktopApp {
    pub(crate) fn new(
        app: KlangApp,
        chrome: WindowChrome,
        local: LocalStore,
        instance: Option<SingleInstance>,
        background: BackgroundSync,
    ) -> Self {
        let saved = local.gui_state();
        let geometry = saved.window.map(sanitize);
        let mut app = app.with_window_chrome(chrome);
        app.state.tray.supported = true;
        app.state.apply_layout_prefs(
            saved.view.as_deref(),
            saved.density.as_deref(),
            saved.port_grouping.as_deref(),
            saved.fx_floating,
        );
        app.state.apply_group_prefs(
            saved
                .groups
                .into_iter()
                .map(|g| (g.name, g.members))
                .collect(),
        );
        app.state.patchbay.folded_chains = saved.folded_chains.into_iter().collect();
        Self {
            saved_layout: app.state.layout_prefs(),
            saved_groups: app.state.group_prefs(),
            saved_folded: app.state.patchbay.folded_chains.clone(),
            last_tray_pref: app.state.tray.enabled,
            app,
            chrome,
            local,
            instance,
            background,
            tray: None,
            tray_tried: false,
            tray_view: None,
            update_waker: None,
            check_restored_place: geometry.is_some_and(|g| g.x.is_some()),
            geometry,
            hidden_start: HiddenStart::Off,
        }
    }

    /// Starts in the system tray without opening the main window, falling back to opening the
    /// window if no tray host is available on startup.
    pub(crate) const fn with_start_hidden(mut self) -> Self {
        self.hidden_start = HiddenStart::PendingFallback;
        self
    }

    const fn tray_wanted(&self) -> bool {
        self.app.state.tray.enabled || !matches!(self.hidden_start, HiddenStart::Off)
    }

    /// Options for the main window, opened where it last was.
    pub(crate) fn main_options(&self) -> Options {
        restore(window_options(self.chrome), self.geometry.as_ref()).zoom(self.app.state.ui_scale)
    }

    /// Writes the layout, patchbay groups, and folded chains to `gui.toml` when they change.
    fn save_layout_if_changed(&mut self) {
        let layout = self.app.state.layout_prefs();
        if layout != self.saved_layout {
            self.local.save_layout(layout);
            self.saved_layout = layout;
        }
        let groups_changed = self.app.state.patchbay.groups.len() != self.saved_groups.len()
            || self
                .app
                .state
                .patchbay
                .groups
                .iter()
                .zip(&self.saved_groups)
                .any(|(g, (name, members))| g.name != *name || g.members != *members);
        if groups_changed {
            let groups = self.app.state.group_prefs();
            self.local.save_groups(&groups);
            self.saved_groups = groups;
        }
        if self.app.state.patchbay.folded_chains != self.saved_folded {
            self.saved_folded = self.app.state.patchbay.folded_chains.clone();
            self.local.save_folded_chains(&self.saved_folded);
        }
    }

    fn save_geometry(&self) {
        if let Some(geometry) = self.geometry {
            self.local.save_window(geometry);
        }
    }

    fn show_main(&mut self, app: &mut AppControl<'_>) -> bool {
        self.show_main_with_token(app, None)
    }

    /// Focuses `Window::MAIN` if open or queues opening it; returns `true` when an open was queued.
    fn show_main_with_token(&mut self, app: &mut AppControl<'_>, token: Option<&str>) -> bool {
        if app.windows().contains(&Window::MAIN) {
            app.focus_window_with_token(Window::MAIN, token);
            false
        } else {
            self.check_restored_place = self.geometry.is_some_and(|g| g.x.is_some());
            app.open_window(Window::MAIN, self.main_options());
            true
        }
    }

    /// Records the window's size and place, keeping the unmaximized size while maximized.
    fn track_geometry(&mut self, ui: &mut Ui<'_>) {
        if self.check_restored_place {
            self.check_restored_place = false;
            bring_on_screen(ui);
        }
        let maximized = ui.window_maximized();
        let previous = self.geometry;
        let next = if maximized {
            previous.map(|g| WindowGeometry { maximized, ..g })
        } else {
            // `ui.window_size()` is scaled down by `ui.zoom()`, whereas `Options::size` takes
            // unzoomed OS logical pixels.
            let (w, h) = ui.window_size();
            let zoom = ui.zoom();
            let place = ui.window_position();
            Some(WindowGeometry {
                width: logical_px(w * zoom),
                height: logical_px(h * zoom),
                x: place.map(|(x, _)| logical_coord(x)),
                y: place.map(|(_, y)| logical_coord(y)),
                maximized,
            })
        };
        self.geometry = next.map(sanitize);
    }

    /// Makes or drops the tray icon to match the preference.
    fn sync_tray(&mut self, app: &AppControl<'_>) {
        if self.app.state.tray.enabled != self.last_tray_pref {
            self.last_tray_pref = self.app.state.tray.enabled;
            self.hidden_start = HiddenStart::Off;
        }
        let wanted = self.tray_wanted();
        if !wanted {
            self.tray = None;
            self.tray_view = None;
            self.tray_tried = false;
            return;
        }
        if self.tray.is_some() || self.tray_tried {
            return;
        }
        self.tray_tried = true;
        match tray_icon().and_then(|icon| Tray::new(APP_ID, &icon).map_err(|e| e.to_string())) {
            Ok(tray) => {
                tray.wake_with(app.waker());
                self.tray = Some(tray);
                self.app.state.tray.unavailable = None;
            }
            Err(reason) => {
                info!(%reason, "no tray icon");
                self.app.state.tray.unavailable = Some(reason);
            }
        }
    }

    /// Rebuilds the tray menu and tooltip when what they show changed.
    fn refresh_tray_menu(&mut self) {
        let Some(tray) = &self.tray else {
            return;
        };
        if self
            .tray_view
            .as_ref()
            .is_some_and(|cur| cur.matches(&self.app.state))
        {
            return;
        }
        let view = TrayView::of(&self.app.state);
        tray.set_tooltip(&view.tooltip());
        tray.set_menu(&view.menu());
        self.tray_view = Some(view);
    }

    fn handle_tray_events(&mut self, app: &mut AppControl<'_>) -> bool {
        let mut opened_main = false;
        let events: Vec<TrayEvent> = self.tray.iter().flat_map(Tray::events).collect();
        for event in events {
            match event {
                TrayEvent::Clicked => opened_main |= self.show_main(app),
                TrayEvent::Menu(id) => opened_main |= self.tray_menu_picked(&id, app),
                other => info!(?other, "unhandled tray event"),
            }
        }
        opened_main
    }

    fn tray_menu_picked(&mut self, id: &str, app: &mut AppControl<'_>) -> bool {
        match MenuPick::parse(id) {
            Some(MenuPick::Show) => self.show_main(app),
            Some(MenuPick::Quit) => {
                self.save_geometry();
                app.quit();
                false
            }
            Some(MenuPick::Profile(name)) => {
                self.app.state.push_command(UiCommand::LoadProfile { name });
                false
            }
            Some(MenuPick::Mute(target)) => {
                self.app
                    .state
                    .push_command(UiCommand::ToggleMute { target });
                false
            }
            None => {
                warn!(id, "unknown tray menu item");
                false
            }
        }
    }
}

/// What a tray menu item does.
#[derive(Debug)]
enum MenuPick {
    Show,
    Quit,
    /// Load the profile with this name.
    Profile(String),
    /// Mute or unmute this channel or device.
    Mute(String),
}

impl MenuPick {
    fn parse(id: &str) -> Option<Self> {
        if id == MENU_SHOW {
            Some(Self::Show)
        } else if id == MENU_QUIT {
            Some(Self::Quit)
        } else if let Some(name) = id.strip_prefix(MENU_PROFILE) {
            Some(Self::Profile(name.to_owned()))
        } else {
            id.strip_prefix(MENU_MUTE)
                .map(|target| Self::Mute(target.to_owned()))
        }
    }
}

impl App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.track_geometry(ui);
        self.app.ui(ui);
        self.save_layout_if_changed();
        // Settings flipped the tray switch: `update` makes or drops the icon.
        if (self.app.state.tray.enabled != self.last_tray_pref
            || self.tray_wanted() != (self.tray.is_some() || self.tray_tried))
            && let Some(waker) = &self.update_waker
        {
            waker.wake();
        }
        self.refresh_tray_menu();
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        self.app.paint(tag, frame, rect);
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if window == Window::MAIN {
            self.save_geometry();
        }
        true
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.update_waker.is_none() {
            self.update_waker = Some(app.waker());
        }
        let mut opening_main = false;
        if let Some(instance) = &self.instance {
            instance.wake_with(app.waker());
            let mut activated = false;
            let mut token: Option<String> = None;
            for activation in instance.activations() {
                if !activation_wants_window(activation.args()) {
                    continue;
                }
                activated = true;
                if let Some(t) = activation.activation_token() {
                    token = Some(t.to_owned());
                }
            }
            if activated {
                opening_main |= self.show_main_with_token(app, token.as_deref());
            }
        }
        self.sync_tray(app);
        if self.hidden_start == HiddenStart::PendingFallback {
            if self.tray.is_none() && app.windows().is_empty() {
                warn!("--hidden requested but no tray host is available; opening main window");
                self.hidden_start = HiddenStart::Off;
                opening_main |= self.show_main(app);
            } else {
                self.hidden_start = HiddenStart::ActiveInTray;
            }
        }
        opening_main |= self.handle_tray_events(app);

        let window_open = app.windows().contains(&Window::MAIN);
        if !window_open {
            (self.background)(&mut self.app.state, &app.waker());
        }
        self.refresh_tray_menu();

        let quit_check = QuitCheck {
            windows_empty: app.windows().is_empty(),
            opening_main,
            has_tray: self.tray.is_some(),
        };
        if quit_check.should_quit() {
            app.quit();
        }
    }
}

/// What the tray shows, compared between frames.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrayView {
    connected: bool,
    active_profile: Option<String>,
    profiles: Vec<String>,
    /// `(id, label, muted)` for each virtual channel.
    channels: Vec<(String, String, bool)>,
}

impl TrayView {
    fn matches(&self, state: &UiState) -> bool {
        self.connected == state.connected
            && self.active_profile == state.active_profile
            && self.profiles.len() == state.profiles.len()
            && self
                .profiles
                .iter()
                .zip(&state.profiles)
                .all(|(a, b)| a == &b.name)
            && self.channels.len() == state.virtual_nodes.len()
            && self
                .channels
                .iter()
                .zip(&state.virtual_nodes)
                .all(|((id, label, muted), v)| {
                    id == &v.id && label == &v.label && *muted == v.muted
                })
    }

    fn of(state: &UiState) -> Self {
        Self {
            connected: state.connected,
            active_profile: state.active_profile.clone(),
            profiles: state.profiles.iter().map(|p| p.name.clone()).collect(),
            channels: state
                .virtual_nodes
                .iter()
                .map(|v| (v.id.clone(), v.label.clone(), v.muted))
                .collect(),
        }
    }

    fn tooltip(&self) -> String {
        match (&self.active_profile, self.connected) {
            (_, false) => "Klang: not connected to klangd".to_owned(),
            (Some(profile), true) => format!("Klang: {profile}"),
            (None, true) => "Klang".to_owned(),
        }
    }

    fn menu(&self) -> TrayMenu {
        let mut menu = TrayMenu::new()
            .item(TrayItem::new(MENU_SHOW, "Show Klang"))
            .separator();
        if !self.profiles.is_empty() {
            let mut profiles = TrayMenu::new();
            for name in &self.profiles {
                let active = self.active_profile.as_deref() == Some(name.as_str());
                profiles = profiles.item(
                    TrayItem::new(format!("{MENU_PROFILE}{name}"), name)
                        .checked(active)
                        .disabled(!self.connected),
                );
            }
            menu = menu.submenu("Profile", profiles);
        }
        if !self.channels.is_empty() {
            let mut mutes = TrayMenu::new();
            for (id, label, muted) in &self.channels {
                mutes = mutes.item(
                    TrayItem::new(format!("{MENU_MUTE}{id}"), label)
                        .checked(*muted)
                        .disabled(!self.connected),
                );
            }
            menu = menu.submenu("Mute", mutes);
        }
        if !self.profiles.is_empty() || !self.channels.is_empty() {
            menu = menu.separator();
        }
        menu.item(TrayItem::new(MENU_QUIT, "Quit Klang"))
    }
}

fn activation_wants_window(args: &[OsString]) -> bool {
    !args.iter().any(|arg| arg == "--hidden")
}

/// Inputs deciding whether the background event loop should exit after an `update` tick.
///
/// `cpui::AppControl::open_window` queues the open for after `update` returns, so an in-flight
/// `opening_main` request must prevent quitting on the same tick when no tray host exists.
#[derive(Debug, Clone, Copy)]
struct QuitCheck {
    windows_empty: bool,
    opening_main: bool,
    has_tray: bool,
}

impl QuitCheck {
    const fn should_quit(self) -> bool {
        self.windows_empty && !self.opening_main && !self.has_tray
    }
}

fn tray_icon() -> Result<Bitmap, String> {
    Bitmap::from_png(TRAY_ICON_PNG).map_err(|err| format!("bad tray icon: {err}"))
}

/// Adds the remembered size, place, and maximized state to `options`.
fn restore(options: Options, geometry: Option<&WindowGeometry>) -> Options {
    let Some(g) = geometry else {
        return options;
    };
    let options = options.size(g.width, g.height).maximized(g.maximized);
    match (g.x, g.y) {
        (Some(x), Some(y)) => options.position(x, y),
        _ => options,
    }
}

/// Clamps a size read from `gui.toml` to what the window accepts.
fn sanitize(g: WindowGeometry) -> WindowGeometry {
    WindowGeometry {
        width: g.width.clamp(MIN_WINDOW_SIZE.0, MAX_WINDOW_SIDE),
        height: g.height.clamp(MIN_WINDOW_SIZE.1, MAX_WINDOW_SIDE),
        ..g
    }
}

/// Moves a window restored onto a screen that is gone back onto the main one.
fn bring_on_screen(ui: &mut Ui<'_>) {
    let Some((x, y)) = ui.window_position() else {
        return;
    };
    let monitors = ui.monitors();
    if monitors.is_empty() {
        return;
    }
    // The title bar has to be reachable, so test a point just inside the top-left corner.
    let (probe_x, probe_y) = (x + 32.0, y + 16.0);
    if monitors
        .iter()
        .any(|m| m.work_area.contains(probe_x, probe_y))
    {
        return;
    }
    let area = monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.first())
        .map(|m| m.work_area);
    if let Some(area) = area {
        warn!(x, y, "restored window was off every screen, moving it back");
        ui.set_window_position(area.x + 64.0, area.y + 64.0);
    }
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=MAX_WINDOW_SIDE before the cast"
)]
fn logical_px(v: f32) -> u32 {
    if v.is_finite() {
        v.round().clamp(0.0, 16_384.0) as u32
    } else {
        0
    }
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "clamped to ±1,000,000 before the cast"
)]
fn logical_coord(v: f32) -> i32 {
    if v.is_finite() {
        v.round().clamp(-1_000_000.0, 1_000_000.0) as i32
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use cpui_test::{Harness, Role, Setup};
    use klang_protocol::ProfileSummary;
    use klang_ui::{PortGrouping, StripDensity};

    use super::*;

    #[test]
    fn remembered_sizes_are_clamped_and_restored() {
        let wild = sanitize(WindowGeometry {
            width: 3,
            height: 99_999,
            x: Some(-200),
            y: Some(10),
            maximized: false,
        });
        assert_eq!(
            (wild.width, wild.height),
            (MIN_WINDOW_SIZE.0, MAX_WINDOW_SIDE)
        );
        assert_eq!((wild.x, wild.y), (Some(-200), Some(10)));

        let options = restore(
            window_options(WindowChrome::System),
            Some(&WindowGeometry {
                width: 1000,
                height: 700,
                x: None,
                y: None,
                maximized: true,
            }),
        );
        assert!(options.maximized);
        let default = restore(window_options(WindowChrome::System), None);
        assert!(!default.maximized);
    }

    #[test]
    fn pixel_conversion_rejects_nan_and_extremes() {
        assert_eq!(logical_px(f32::NAN), 0);
        assert_eq!(logical_px(-5.0), 0);
        assert_eq!(logical_px(1023.6), 1024);
        assert_eq!(logical_px(1e9), MAX_WINDOW_SIDE);
        assert_eq!(logical_coord(f32::INFINITY), 0);
        assert_eq!(logical_coord(-1919.4), -1919);
    }

    #[test]
    fn tray_menu_lists_profiles_and_channels_and_follows_state() {
        let mut state = UiState::demo_console();
        state.connected = true;
        state.profiles = vec![
            ProfileSummary {
                name: "streaming".to_owned(),
                active: true,
            },
            ProfileSummary {
                name: "music".to_owned(),
                active: false,
            },
        ];
        let view = TrayView::of(&state);
        assert_eq!(view.tooltip(), "Klang: streaming");
        assert_eq!(view.profiles, ["streaming", "music"]);
        assert_ne!(view.channels, []);

        // Muting a channel changes what the menu shows, so it is rebuilt.
        state.virtual_nodes[0].muted = !state.virtual_nodes[0].muted;
        assert_ne!(TrayView::of(&state), view);

        state.connected = false;
        assert_eq!(
            TrayView::of(&state).tooltip(),
            "Klang: not connected to klangd"
        );
    }

    #[test]
    fn tray_menu_ids_roundtrip_to_picks() {
        let state = UiState::demo_console();
        let channel = state.virtual_nodes[0].id.clone();
        let view = TrayView {
            connected: true,
            active_profile: None,
            profiles: vec!["music:loud".to_owned()],
            channels: vec![(channel.clone(), "Desktop".to_owned(), false)],
        };
        // The menu builds; ids are what `parse` reads back.
        drop(view.menu());

        assert!(matches!(MenuPick::parse(MENU_SHOW), Some(MenuPick::Show)));
        assert!(matches!(MenuPick::parse(MENU_QUIT), Some(MenuPick::Quit)));
        // A profile name may itself hold the separator.
        assert!(matches!(
            MenuPick::parse("profile:music:loud"),
            Some(MenuPick::Profile(name)) if name == "music:loud"
        ));
        assert!(matches!(
            MenuPick::parse(&format!("{MENU_MUTE}{channel}")),
            Some(MenuPick::Mute(target)) if target == channel
        ));
        assert!(MenuPick::parse("bogus").is_none());
    }

    #[test]
    fn tray_switch_is_offered_once_wrapped() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = DesktopApp::new(
            KlangApp::new(UiState::default()),
            WindowChrome::System,
            LocalStore::new(Some(dir.path().to_path_buf())),
            None,
            Box::new(|_, _| {}),
        );
        assert!(desktop.app.state.tray.supported);
        assert!(UiState::default().tray.enabled);
    }

    #[test]
    fn start_hidden_keeps_tray_preference_untouched_and_guards_quit_and_activation() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = UiState::default();
        state.tray.enabled = false;
        let desktop = DesktopApp::new(
            KlangApp::new(state),
            WindowChrome::System,
            LocalStore::new(Some(dir.path().to_path_buf())),
            None,
            Box::new(|_, _| {}),
        )
        .with_start_hidden();

        // `--hidden` asks for a tray icon for this session without flipping the saved setting.
        assert!(!desktop.app.state.tray.enabled);
        assert!(desktop.tray_wanted());

        // Queuing `Window::MAIN` during `--hidden` no-tray fallback must not quit on the same tick.
        assert!(
            !QuitCheck {
                windows_empty: true,
                opening_main: true,
                has_tray: false,
            }
            .should_quit()
        );
        assert!(
            QuitCheck {
                windows_empty: true,
                opening_main: false,
                has_tray: false,
            }
            .should_quit()
        );
        assert!(
            !QuitCheck {
                windows_empty: true,
                opening_main: false,
                has_tray: true,
            }
            .should_quit()
        );
        assert!(
            !QuitCheck {
                windows_empty: false,
                opening_main: false,
                has_tray: false,
            }
            .should_quit()
        );

        // Re-launching `klang-gui --hidden` must not pop open the existing instance's window.
        assert!(!activation_wants_window(&[OsString::from("--hidden")]));
        assert!(activation_wants_window(&[]));
        assert!(activation_wants_window(&[
            OsString::from("--theme"),
            OsString::from("dark"),
        ]));
    }

    #[test]
    fn layout_is_restored_from_gui_toml_and_saved_when_changed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gui.toml"),
            "view = \"mixer\"\ndensity = \"compact\"\nport_grouping = \"bundled\"\n\n[[groups]]\nname = \"Apps\"\nmembers = [\"virtual:desktop\", \"virtual:music\"]\n",
        )
        .unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));
        let desktop = DesktopApp::new(
            KlangApp::new(UiState::demo_console()),
            WindowChrome::System,
            local.clone(),
            None,
            Box::new(|_, _| {}),
        );
        let mut h = Harness::with(Setup::new().size(1280, 820), desktop);
        assert_eq!(h.app.app.state.density, StripDensity::Compact);
        assert_eq!(h.app.app.state.patchbay.grouping, PortGrouping::Bundled);

        // Picking a density in the top bar writes it straight away.
        h.click(Role::RadioButton, "Broadcast");
        assert_eq!(h.app.app.state.density, StripDensity::Broadcast);
        let saved = local.gui_state();
        assert_eq!(saved.density.as_deref(), Some("broadcast"));
        assert_eq!(saved.port_grouping.as_deref(), Some("bundled"));

        // Switching views is remembered too.
        h.click(Role::Button, "Patchbay");
        assert_eq!(local.gui_state().view.as_deref(), Some("patchbay"));
        h.click(Role::RadioButton, "Channels");
        assert_eq!(local.gui_state().port_grouping.as_deref(), Some("channels"));

        // The saved group is back as one card; ungrouping it and popping effects out are kept.
        h.get(Role::Group, "Apps");
        h.click(Role::Button, "Open Apps");
        h.click(Role::Button, "Ungroup");
        assert_eq!(local.gui_state().groups.len(), 0);
        h.app.app.state.select_virtual_for_dsp("desktop");
        h.frame();
        h.click(Role::Button, "Pop out effects");
        assert_eq!(local.gui_state().fx_floating, Some(true));
    }

    #[test]
    fn zoomed_window_sets_initial_zoom_and_remembers_unzoomed_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));
        let mut state = UiState::demo_console();
        state.set_ui_scale(2.0);
        let desktop = DesktopApp::new(
            KlangApp::new(state),
            WindowChrome::System,
            local.clone(),
            None,
            Box::new(|_, _| {}),
        );
        assert_eq!(desktop.main_options().zoom, 2.0);

        let mut h = Harness::with(Setup::new().size(1280, 820), desktop);
        h.settle();
        assert_eq!(h.ctx.zoom(), 2.0);

        // `track_geometry` must multiply back by `ui.zoom()` so closing at 200% does not shrink
        // the saved window size to 640x410.
        h.app.save_geometry();
        let saved = local.gui_state().window.expect("window geometry saved");
        assert_eq!((saved.width, saved.height), (1280, 820));
    }
}
