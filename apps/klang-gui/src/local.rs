//! Local `klang-gui` state: theme files and `gui.toml` (never sent to `klangd`).

use std::path::PathBuf;

use klang_config::{ConfigStore, GuiStateConfig, THEMES_DIR, ThemeOrigin};
use klang_ui::{LocalRequest, ThemeCatalog, ThemeSource, ThemeSourceFile, UiState};
use tracing::{info, warn};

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
        let files = self
            .store
            .discover_themes()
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

    /// The theme chosen last time, if any.
    pub(crate) fn saved_theme(&self) -> Option<String> {
        match self.store.load_gui_state() {
            Ok(state) => state.theme,
            Err(err) => {
                warn!(%err, "ignoring unreadable gui.toml");
                None
            }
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
                    let saved = GuiStateConfig {
                        theme: Some(state.theme_id().to_owned()),
                    };
                    if let Err(err) = self.store.save_gui_state(&saved) {
                        warn!(%err, "could not remember the theme");
                        state.toast = Some(format!(
                            "Theme applied, but it could not be saved for next time: {err}"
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
                    state.toast = None;
                    state.install_themes(catalog);
                    if state.toast.is_none() {
                        state.toast = Some(match problems {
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
        state.apply_startup_theme(local.saved_theme().as_deref());
        assert_eq!(state.theme_id(), "klang-dark");

        assert!(!local.serve(&mut state));
        state.choose_theme("ocean");
        assert!(local.serve(&mut state));
        assert_eq!(local.saved_theme().as_deref(), Some("ocean"));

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
        state.apply_startup_theme(local.saved_theme().as_deref());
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
}
