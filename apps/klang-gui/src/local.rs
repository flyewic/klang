//! Local `klang-gui` state: theme files and `gui.toml` (never sent to `klangd`).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use cpui::Waker;
use klang_config::{
    ConfigStore, DiscoveredThemeFile, GuiStateConfig, NodeGroupConfig, THEMES_DIR, ThemeOrigin,
    WindowGeometry,
};
use klang_ui::{LayoutPrefs, LocalRequest, ThemeCatalog, ThemeSource, ThemeSourceFile, UiState};
use tracing::{info, warn};

const THEME_WATCH_INTERVAL: Duration = Duration::from_secs(2);
const MAX_HASHED_THEME_BYTES: u64 = 64 * 1024;
const MAX_THEME_FILE_BYTES: u64 = 1024 * 1024;

/// Reads themes and remembers GUI choices under the Klang config directory.
#[derive(Debug, Clone)]
pub(crate) struct LocalStore {
    store: ConfigStore,
}

impl LocalStore {
    /// `config_dir` overrides `$XDG_CONFIG_HOME/klang` and, like `klangd`, disables the
    /// `/etc/klang` fallback.
    pub(crate) fn new(config_dir: Option<PathBuf>) -> Self {
        Self {
            store: config_dir.map_or_else(ConfigStore::default_location, ConfigStore::new),
        }
    }

    /// Directory users drop theme files into.
    pub(crate) fn theme_dir(&self) -> PathBuf {
        self.store.root().join(THEMES_DIR)
    }

    /// Built-in themes plus every theme file found, logging what had to be skipped.
    pub(crate) fn load_themes(&self) -> ThemeCatalog {
        let files = discover_themes_bounded(&self.store)
            .into_iter()
            .map(|found| ThemeSourceFile {
                id: found.id,
                path: found.path,
                source: match found.origin {
                    ThemeOrigin::User => ThemeSource::User,
                    ThemeOrigin::System => ThemeSource::System,
                },
                toml: found.source,
            })
            .collect();
        let catalog = ThemeCatalog::with_files(files);
        for problem in catalog.diagnostics() {
            warn!(%problem, "theme file problem");
        }
        let external = catalog
            .themes()
            .iter()
            .filter(|t| t.source != ThemeSource::BuiltIn)
            .count();
        let dir = self.theme_dir();
        info!(external, dir = %dir.display(), "loaded themes");
        catalog
    }

    /// What `gui.toml` holds, or the defaults when it is missing or unreadable.
    pub(crate) fn gui_state(&self) -> GuiStateConfig {
        self.store.load_gui_state().unwrap_or_else(|err| {
            warn!(%err, "ignoring unreadable gui.toml");
            GuiStateConfig::default()
        })
    }

    /// Changes `gui.toml` with `edit`, keeping the keys it leaves alone.
    ///
    /// Fails instead of overwriting if the existing `gui.toml` is unreadable or malformed.
    fn update_gui_state(&self, edit: impl FnOnce(&mut GuiStateConfig)) -> klang_config::Result<()> {
        let mut saved = self.store.load_gui_state()?;
        edit(&mut saved);
        self.store.save_gui_state(&saved)
    }

    /// Remembers the view, strip density, and port grouping. Logged only on failure: it runs
    /// whenever the layout changes, and a toast each time would be noise.
    pub(crate) fn save_layout(&self, layout: LayoutPrefs) {
        if let Err(err) = self.update_gui_state(|s| {
            s.view = Some(layout.view.to_owned());
            s.density = Some(layout.density.to_owned());
            s.port_grouping = Some(layout.port_grouping.to_owned());
            s.fx_floating = Some(layout.fx_floating);
        }) {
            warn!(%err, "could not remember the layout");
        }
    }

    /// Remembers which effect chains the patchbay draws folded, logged only on failure.
    pub(crate) fn save_folded_chains(&self, folded: &BTreeSet<String>) {
        if let Err(err) =
            self.update_gui_state(|s| s.folded_chains = folded.iter().cloned().collect())
        {
            warn!(%err, "could not remember the folded effect chains");
        }
    }

    /// Remembers the patchbay node groups, logged only on failure like the layout.
    pub(crate) fn save_groups(&self, groups: &[(String, Vec<String>)]) {
        if let Err(err) = self.update_gui_state(|s| {
            s.groups = groups
                .iter()
                .map(|(name, members)| NodeGroupConfig {
                    name: name.clone(),
                    members: members.clone(),
                })
                .collect();
        }) {
            warn!(%err, "could not remember the patchbay groups");
        }
    }

    /// Remembers the main window's size and place. A read-only `gui.toml` is only logged: the
    /// window has already closed, so there is nobody to tell.
    pub(crate) fn save_window(&self, geometry: WindowGeometry) {
        if let Err(err) = self.update_gui_state(|s| s.window = Some(geometry)) {
            warn!(%err, "could not remember the window size");
        }
    }

    /// Carries out the UI's queued local requests. Returns whether any ran, so the caller can
    /// schedule a repaint for the resulting theme or toast.
    pub(crate) fn serve(&self, state: &mut UiState) -> bool {
        let requests = state.drain_local_requests();
        let served = !requests.is_empty();
        for request in requests {
            match request {
                LocalRequest::SaveGuiState => {
                    let theme = state.theme_id().to_owned();
                    let tray = state.tray.enabled;
                    if let Err(err) = self.update_gui_state(|s| {
                        s.theme = Some(theme);
                        s.tray = Some(tray);
                    }) {
                        warn!(%err, "could not save gui.toml");
                        state.set_toast(format!(
                            "Setting applied, but it could not be saved for next time: {err}"
                        ));
                    }
                }
                LocalRequest::SaveUiScale => {
                    let ui_scale = round_ui_scale_f64(state.ui_scale);
                    if let Err(err) = self.update_gui_state(|s| {
                        s.ui_scale = Some(ui_scale);
                    }) {
                        warn!(%err, "could not save gui.toml");
                        state.set_toast(format!(
                            "Setting applied, but it could not be saved for next time: {err}"
                        ));
                    }
                }
                LocalRequest::OpenReleasesPage => {
                    if let Err(err) = open_url(klang_ui::RELEASES_URL) {
                        warn!(%err, "could not open the releases page");
                        state.set_toast(format!(
                            "Could not open a browser ({err}). Releases are at {}",
                            klang_ui::RELEASES_URL
                        ));
                    }
                }
                LocalRequest::ReloadThemes => {
                    let catalog = self.load_themes();
                    let custom = catalog
                        .themes()
                        .iter()
                        .filter(|t| t.source != ThemeSource::BuiltIn)
                        .count();
                    let problems = catalog.diagnostics().len();
                    state.clear_toast();
                    state.install_themes(catalog);
                    if state.toast.is_none() {
                        state.set_toast(match problems {
                            0 => format!("Reloaded themes: {custom} custom."),
                            n => format!(
                                "Reloaded themes: {custom} custom, {n} with problems (see \
                                 Settings → Appearance)."
                            ),
                        });
                    }
                }
            }
        }
        served
    }

    /// Reloads themes in response to a background file change without showing a toast when
    /// everything loaded cleanly.
    pub(crate) fn reload_themes_quiet(&self, state: &mut UiState) {
        let catalog = self.load_themes();
        let problems = catalog.diagnostics().len();
        state.install_themes(catalog);
        if problems > 0 && state.toast.is_none() {
            state.set_toast(format!(
                "Theme reload had {problems} problem(s) (see Settings → Appearance)."
            ));
        }
    }
}

/// Rounds a clamped scale factor to two decimal places as `f64` so `gui.toml` writes `1.1`
/// instead of `f32`'s `1.100000023841858`.
fn round_ui_scale_f64(scale: f32) -> f64 {
    (f64::from(klang_ui::clamp_ui_scale(scale)) * 100.0).round() / 100.0
}

#[derive(Debug, Default)]
struct ThemeWatchState {
    waker: Option<Waker>,
    dirty: bool,
}

/// Polls the user themes directory in the background and wakes CPUI when `.toml` files change.
pub(crate) struct ThemeWatcher {
    shared: Arc<Mutex<ThemeWatchState>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl ThemeWatcher {
    /// Starts watching `dir` for `.toml` additions, edits, or removals.
    pub(crate) fn spawn(dir: PathBuf) -> Self {
        let shared = Arc::new(Mutex::new(ThemeWatchState::default()));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_shared = Arc::clone(&shared);
        let thread_stop = Arc::clone(&stop);
        let handle = match thread::Builder::new()
            .name("klang-gui-theme-watch".to_owned())
            .spawn(move || {
                let mut last = theme_dir_fingerprint(&dir);
                let (lock, cvar) = &*thread_stop;
                let mut stopped = match lock.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                while !*stopped {
                    let (guard, _) = match cvar.wait_timeout(stopped, THEME_WATCH_INTERVAL) {
                        Ok(res) => res,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    stopped = guard;
                    if *stopped {
                        break;
                    }
                    drop(stopped);
                    let current = theme_dir_fingerprint(&dir);
                    if current != last {
                        last = current;
                        if let Ok(mut watch_state) = thread_shared.lock() {
                            watch_state.dirty = true;
                            if let Some(ref waker) = watch_state.waker {
                                waker.wake();
                            }
                        }
                    }
                    stopped = match lock.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
            }) {
            Ok(h) => Some(h),
            Err(err) => {
                warn!(%err, "failed to start theme watcher thread");
                None
            }
        };
        Self {
            shared,
            stop,
            handle,
        }
    }

    /// Registers `waker` and reloads themes if the watcher observed a filesystem change.
    pub(crate) fn poll(&self, local: &LocalStore, state: &mut UiState, waker: &Waker) -> bool {
        let dirty = self.shared.lock().is_ok_and(|mut guard| {
            if guard.waker.is_none() {
                guard.waker = Some(waker.clone());
            }
            let was_dirty = guard.dirty;
            guard.dirty = false;
            was_dirty
        });
        if dirty {
            local.reload_themes_quiet(state);
        }
        dirty
    }
}

impl Drop for ThemeWatcher {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            drop(handle.join());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ThemeFileStamp {
    name: OsString,
    len: u64,
    modified: Option<SystemTime>,
    content_hash: Option<u64>,
}

/// Opens `url` with the desktop's default handler (`xdg-open`), without a shell.
///
/// The child inherits the session environment (`xdg-open` needs `DISPLAY`, `WAYLAND_DISPLAY`,
/// and the D-Bus address to reach the browser) but no stdio, and a helper thread reaps it.
fn open_url(url: &str) -> std::io::Result<()> {
    let mut child = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    thread::Builder::new()
        .name("klang-gui-xdg-open".to_owned())
        .spawn(move || drop(child.wait()))?;
    Ok(())
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn read_theme_file(path: &Path) -> Result<String, String> {
    match klang_config::read_bounded_string(path, MAX_THEME_FILE_BYTES) {
        Ok(raw) => Ok(raw),
        Err(klang_config::ConfigError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Err("file disappeared or is a dangling symlink".to_owned())
        }
        Err(err) => Err(format!("cannot read file: {err}")),
    }
}

fn list_theme_stems(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("cannot read {}: {err}", dir.display())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("cannot read {}: {err}", dir.display()))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("toml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            names.push(stem.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// User-first theme discovery using the bounded regular-file reader (never blocks on FIFOs or
/// reads oversized user-supplied files).
fn discover_themes_bounded(store: &ConfigStore) -> Vec<DiscoveredThemeFile> {
    let user_dir = store.root().join(THEMES_DIR);
    let system_dir = store.fallback_root().map(|root| root.join(THEMES_DIR));
    let mut found = Vec::new();
    for (dir, origin) in [
        (Some(user_dir), ThemeOrigin::User),
        (system_dir, ThemeOrigin::System),
    ] {
        let Some(dir) = dir else {
            continue;
        };
        let stems = match list_theme_stems(&dir) {
            Ok(stems) => stems,
            Err(err) => {
                found.push(DiscoveredThemeFile {
                    id: String::new(),
                    path: dir,
                    origin,
                    source: Err(err),
                });
                continue;
            }
        };
        for id in stems {
            if found.iter().any(|f| f.id == id) {
                continue;
            }
            let path = dir.join(format!("{id}.toml"));
            let source = klang_config::validate_slug("theme", &id)
                .map_err(|err| err.to_string())
                .and_then(|()| read_theme_file(&path));
            found.push(DiscoveredThemeFile {
                id,
                path,
                origin,
                source,
            });
        }
    }
    found
}

fn theme_dir_fingerprint(dir: &Path) -> Vec<ThemeFileStamp> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut stamps = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }
        // Refuse non-regular files before opening so a FIFO/device never blocks the watcher.
        let Ok(pre_meta) = fs::metadata(&path) else {
            continue;
        };
        if !pre_meta.is_file() {
            continue;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        let content_hash = if file
            .take(MAX_HASHED_THEME_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_ok()
            && u64::try_from(bytes.len()).is_ok_and(|n| n <= MAX_HASHED_THEME_BYTES)
        {
            Some(fnv1a_64(&bytes))
        } else {
            None
        };
        stamps.push(ThemeFileStamp {
            name: entry.file_name(),
            len: meta.len(),
            modified: meta.modified().ok(),
            content_hash,
        });
    }
    stamps.sort_by(|a, b| a.name.cmp(&b.name));
    stamps
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn picking_reloading_and_remembering_themes() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join(THEMES_DIR);
        fs::create_dir_all(&themes).unwrap();
        fs::write(
            themes.join("ocean.toml"),
            "name = \"Ocean\"\ninherits = \"klang-dark\"\n[colors]\naccent = \"#2bb3c0\"\n",
        )
        .unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));

        let mut state = UiState::default();
        state.install_themes(local.load_themes());
        state.apply_startup_theme(local.gui_state().theme.as_deref());
        assert_eq!(state.theme_id(), "klang-dark");

        assert!(!local.serve(&mut state));
        state.choose_theme("ocean");
        assert!(local.serve(&mut state));
        assert_eq!(local.gui_state().theme.as_deref(), Some("ocean"));

        // Edit the file, then reload: the active theme picks up the change.
        fs::write(
            themes.join("ocean.toml"),
            "name = \"Ocean\"\ninherits = \"klang-dark\"\n[colors]\naccent = \"#ff0000\"\n",
        )
        .unwrap();
        state.local_requests.push(LocalRequest::ReloadThemes);
        local.serve(&mut state);
        assert_eq!(state.theme_id(), "ocean");
        assert_eq!(state.theme.ui.accent, cpui::Color::hex(0xff_00_00));
        assert!(state.toast.as_deref().unwrap().contains("1 custom"));

        // Delete it and reload: fall back to the default with a toast.
        fs::remove_file(themes.join("ocean.toml")).unwrap();
        state.local_requests.push(LocalRequest::ReloadThemes);
        local.serve(&mut state);
        assert_eq!(state.theme_id(), "klang-dark");
        assert!(
            state
                .toast
                .as_deref()
                .unwrap()
                .contains("no longer available")
        );
    }

    #[test]
    fn theme_tray_and_window_saves_keep_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));
        let window = WindowGeometry {
            width: 1200,
            height: 800,
            x: Some(10),
            y: Some(20),
            maximized: false,
        };
        local.save_window(window);

        let mut state = UiState::default();
        state.install_themes(local.load_themes());
        state.choose_theme("slate-light");
        state.choose_ui_scale(1.1);
        state.toggle_tray();
        assert!(local.serve(&mut state));

        let saved = local.gui_state();
        assert_eq!(saved.theme.as_deref(), Some("slate-light"));
        assert_eq!(saved.ui_scale, Some(1.1));
        assert_eq!(saved.tray, Some(false));
        assert_eq!(saved.window, Some(window));
        let raw_toml = fs::read_to_string(dir.path().join("gui.toml")).unwrap();
        assert!(
            raw_toml.contains("ui_scale = 1.1\n"),
            "gui.toml should serialize clean decimal ui_scale: {raw_toml}"
        );

        local.save_window(WindowGeometry {
            maximized: true,
            ..window
        });
        let resaved = local.gui_state();
        assert_eq!(resaved.theme.as_deref(), Some("slate-light"));
        assert_eq!(resaved.ui_scale, Some(1.1));
        assert!(resaved.window.unwrap().maximized);
    }

    #[test]
    fn session_ui_scale_override_is_not_persisted_by_unrelated_saves() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("gui.toml"), "ui_scale = 1.25\n").unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));

        // Simulate launching with `--ui-scale 2.0`: `set_ui_scale` applies for this session only.
        let mut state = UiState::default();
        state.install_themes(local.load_themes());
        state.set_ui_scale(2.0);

        // Changing unrelated settings (theme, tray) must not overwrite the saved `ui_scale`.
        state.choose_theme("slate-light");
        state.toggle_tray();
        assert!(local.serve(&mut state));
        let saved = local.gui_state();
        assert_eq!(saved.theme.as_deref(), Some("slate-light"));
        assert_eq!(saved.tray, Some(false));
        assert_eq!(saved.ui_scale, Some(1.25));

        // Explicitly changing the scale in-app persists the new scale while keeping other keys.
        state.choose_ui_scale(1.5);
        assert!(local.serve(&mut state));
        let updated = local.gui_state();
        assert_eq!(updated.theme.as_deref(), Some("slate-light"));
        assert_eq!(updated.tray, Some(false));
        assert_eq!(updated.ui_scale, Some(1.5));
    }

    #[test]
    fn broken_saved_theme_falls_back_on_startup() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join(THEMES_DIR);
        fs::create_dir_all(&themes).unwrap();
        fs::write(
            themes.join("bad.toml"),
            "inherits = \"klang-dark\"\n[colors]\naccent = 3\n",
        )
        .unwrap();
        fs::write(dir.path().join("gui.toml"), "theme = \"bad\"\n").unwrap();
        let local = LocalStore::new(Some(dir.path().to_path_buf()));
        let mut state = UiState::default();
        state.install_themes(local.load_themes());
        state.apply_startup_theme(local.gui_state().theme.as_deref());
        assert_eq!(state.theme_id(), "klang-dark");
        assert!(
            state
                .toast
                .as_deref()
                .unwrap()
                .contains("could not be loaded")
        );
        assert_eq!(state.themes.diagnostics().len(), 1);
    }

    #[test]
    fn theme_fingerprint_detects_create_edit_and_delete_and_quiet_reload_updates_active_theme() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join(THEMES_DIR);
        let initial = theme_dir_fingerprint(&themes);
        assert_eq!(initial, []);

        fs::create_dir_all(&themes).unwrap();
        let theme_path = themes.join("live.toml");
        fs::write(
            &theme_path,
            "name = \"Live\"\ninherits = \"klang-dark\"\n[colors]\naccent = \"#112233\"\n",
        )
        .unwrap();
        let after_create = theme_dir_fingerprint(&themes);
        assert_ne!(after_create, initial);

        let local = LocalStore::new(Some(dir.path().to_path_buf()));
        let mut state = UiState::default();
        state.install_themes(local.load_themes());
        state.choose_theme("live");
        assert_eq!(state.theme.ui.accent, cpui::Color::hex(0x11_22_33));

        // Same byte length edit in place must still change the fingerprint.
        fs::write(
            &theme_path,
            "name = \"Live\"\ninherits = \"klang-dark\"\n[colors]\naccent = \"#445566\"\n",
        )
        .unwrap();
        let after_edit = theme_dir_fingerprint(&themes);
        assert_ne!(after_edit, after_create);

        local.reload_themes_quiet(&mut state);
        assert_eq!(state.theme_id(), "live");
        assert_eq!(state.theme.ui.accent, cpui::Color::hex(0x44_55_66));
        assert!(state.toast.is_none());

        fs::remove_file(&theme_path).unwrap();
        let after_delete = theme_dir_fingerprint(&themes);
        assert_eq!(after_delete, []);
    }
}
