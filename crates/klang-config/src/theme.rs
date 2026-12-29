//! Discovery of `klang-gui` theme files (`themes/*.toml`) and local GUI state (`gui.toml`).
//!
//! Only the file side lives here: which directories are searched, read-only symlinks, and the
//! user-over-system precedence. The theme schema itself belongs to `klang-ui`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::fs::{MAX_THEME_FILE_BYTES, read_bounded_string, validate_slug};

/// Subdirectory of the config root holding theme files.
pub const THEMES_DIR: &str = "themes";

/// Where a discovered theme file lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeOrigin {
    /// `$XDG_CONFIG_HOME/klang/themes` (or `--config-dir`).
    User,
    /// `/etc/klang/themes`.
    System,
}

/// A theme file found on disk, parsed or not.
#[derive(Debug, Clone)]
pub struct DiscoveredThemeFile {
    /// Theme ID (the file name without `.toml`).
    pub id: String,
    /// Path the file was read from (it may be a read-only symlink).
    pub path: PathBuf,
    /// Directory it came from.
    pub origin: ThemeOrigin,
    /// The file's TOML, or why it could not be read.
    pub source: Result<String, String>,
}

/// Lists `*.toml` themes in `user_dir`, then those in `system_dir` that the user has not
/// replaced, and reads them. Files are read through symlinks (Nix store files are fine);
/// unreadable files and directories are returned with their error so callers can report them.
/// Parsing is up to the caller (`klang-ui` owns the theme schema).
pub fn discover_theme_files(
    user_dir: &Path,
    system_dir: Option<&Path>,
) -> Vec<DiscoveredThemeFile> {
    let mut found: Vec<DiscoveredThemeFile> = Vec::new();
    for (dir, origin) in [
        (Some(user_dir), ThemeOrigin::User),
        (system_dir, ThemeOrigin::System),
    ] {
        let Some(dir) = dir else {
            continue;
        };
        let stems = match list_theme_stems(dir) {
            Ok(stems) => stems,
            Err(err) => {
                found.push(DiscoveredThemeFile {
                    id: String::new(),
                    path: dir.to_path_buf(),
                    origin,
                    source: Err(err.to_string()),
                });
                continue;
            }
        };
        for id in stems {
            if found.iter().any(|f| f.id == id) {
                continue;
            }
            let path = dir.join(format!("{id}.toml"));
            let source = validate_slug("theme", &id)
                .map_err(|err| err.to_string())
                .and_then(|()| read_theme(&path));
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

fn list_theme_stems(dir: &Path) -> Result<Vec<String>, ConfigError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ConfigError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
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

fn read_theme(path: &Path) -> Result<String, String> {
    match read_bounded_string(path, MAX_THEME_FILE_BYTES) {
        Ok(raw) => Ok(raw),
        Err(ConfigError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            Err("file disappeared or is a dangling symlink".to_owned())
        }
        Err(err) => Err(format!("cannot read file: {err}")),
    }
}

/// Presentation state `klang-gui` keeps between runs (`gui.toml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GuiStateConfig {
    /// Active theme ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Interface scale factor (`0.75..=2.0`, `1.0` = 100%). `None` means `1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_scale: Option<f64>,
    /// Whether to show a tray icon and keep running in it when the window closes. `None` means
    /// the default (on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray: Option<bool>,
    /// View shown last (`mixer`, `patchbay`, `midi`, `plugins`, `settings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Mixer strip density (`compact`, `standard`, `broadcast`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    /// Patchbay port grouping (`channels`, `bundled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_grouping: Option<String>,
    /// Whether the patchbay effects panel floats over the graph instead of docking under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_floating: Option<bool>,
    /// Patchbay node groups (`[[groups]]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<NodeGroupConfig>,
    /// Effect chains (`dsp.*` targets) the patchbay draws as one card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folded_chains: Vec<String>,
    /// Main window size and place when it last closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowGeometry>,
}

/// Nodes the patchbay draws as one card (`[[groups]]` in `gui.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeGroupConfig {
    /// Display name.
    pub name: String,
    /// Members: `virtual:<id>` for a klang strip, otherwise the PipeWire `node.name`.
    #[serde(default)]
    pub members: Vec<String>,
}

/// Where the main window was and how large, in logical pixels (`[window]` in `gui.toml`).
///
/// Values are read from a user-editable file: `klang-gui` clamps them before use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// Width when not maximized.
    pub width: u32,
    /// Height when not maximized.
    pub height: u32,
    /// Left edge when not maximized, if the desktop reports it (Wayland does not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    /// Top edge when not maximized, if the desktop reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    /// Whether the window was maximized.
    #[serde(default)]
    pub maximized: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_prefers_user_files_and_keeps_errors() {
        let user = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        fs::write(
            user.path().join("ocean.toml"),
            "inherits = \"klang-dark\"\n",
        )
        .unwrap();
        fs::write(system.path().join("ocean.toml"), "appearance = \"light\"\n").unwrap();
        fs::write(system.path().join("paper.toml"), "appearance = \"light\"\n").unwrap();
        fs::write(user.path().join("broken.toml"), "inherits = [\n").unwrap();
        fs::write(user.path().join("notes.txt"), "ignored").unwrap();
        let found = discover_theme_files(user.path(), Some(system.path()));
        let ids: Vec<_> = found.iter().map(|f| (f.id.as_str(), f.origin)).collect();
        assert_eq!(
            ids,
            [
                ("broken", ThemeOrigin::User),
                ("ocean", ThemeOrigin::User),
                ("paper", ThemeOrigin::System)
            ]
        );
        assert!(found[0].source.as_ref().unwrap().contains("inherits = ["));
        assert_eq!(
            found[1].source.as_deref(),
            Ok("inherits = \"klang-dark\"\n")
        );
        assert!(discover_theme_files(&user.path().join("missing"), None).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_symlinked_themes_load() {
        use std::os::unix::fs::PermissionsExt as _;
        let store = tempfile::tempdir().unwrap();
        let target = store.path().join("nix-theme.toml");
        fs::write(&target, "appearance = \"dark\"\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
        let user = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&target, user.path().join("nix.toml")).unwrap();
        std::os::unix::fs::symlink(
            store.path().join("gone.toml"),
            user.path().join("gone.toml"),
        )
        .unwrap();
        let found = discover_theme_files(user.path(), None);
        assert_eq!(found.len(), 2);
        let gone = found.iter().find(|f| f.id == "gone").unwrap();
        assert!(gone.source.as_ref().unwrap_err().contains("dangling"));
        let nix = found.iter().find(|f| f.id == "nix").unwrap();
        assert_eq!(nix.source.as_deref(), Ok("appearance = \"dark\"\n"));
    }

    #[test]
    fn gui_state_roundtrips_and_older_files_still_parse() {
        let full = GuiStateConfig {
            theme: Some("ocean".to_owned()),
            ui_scale: Some(1.25),
            tray: Some(false),
            view: Some("patchbay".to_owned()),
            density: Some("compact".to_owned()),
            port_grouping: Some("bundled".to_owned()),
            fx_floating: Some(true),
            folded_chains: vec!["mic".to_owned()],
            groups: vec![NodeGroupConfig {
                name: "Voice".to_owned(),
                members: vec!["virtual:mic".to_owned(), "alsa_input.usb-Shure".to_owned()],
            }],
            window: Some(WindowGeometry {
                width: 1400,
                height: 900,
                x: Some(-1200),
                y: Some(40),
                maximized: true,
            }),
        };
        let text = toml::to_string(&full).unwrap();
        assert!(text.contains("ui_scale = 1.25"), "{text}");
        assert_eq!(toml::from_str::<GuiStateConfig>(&text).unwrap(), full);

        let clean_decimal = GuiStateConfig {
            ui_scale: Some(1.1),
            ..GuiStateConfig::default()
        };
        assert_eq!(toml::to_string(&clean_decimal).unwrap(), "ui_scale = 1.1\n");

        // A file from before tray, ui_scale, and window were remembered.
        let old: GuiStateConfig = toml::from_str("theme = \"ocean\"\n").unwrap();
        assert_eq!((old.tray, old.ui_scale, old.window), (None, None, None));

        // Wayland reports no position, and an unmaximized window leaves the flag out.
        let wayland: GuiStateConfig =
            toml::from_str("[window]\nwidth = 900\nheight = 600\n").unwrap();
        let w = wayland.window.unwrap();
        assert_eq!((w.x, w.y, w.maximized), (None, None, false));
    }
}
