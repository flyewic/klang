//! Atomic TOML file store under `$XDG_CONFIG_HOME/klang/`.

use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;

use crate::CONFIG_DIR_NAME;
use crate::error::{ConfigError, Result};
use crate::model::{EffectPresetConfig, GlobalConfig, ProfileConfig};

/// Returns the default Klang configuration root (`$XDG_CONFIG_HOME/klang` or `~/.config/klang`).
///
/// Relative `XDG_CONFIG_HOME` values are ignored per the XDG Base Directory Specification.
pub fn default_config_dir() -> PathBuf {
    resolve_config_dir(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn resolve_config_dir(xdg_config_home: Option<&OsStr>, home: Option<&OsStr>) -> PathBuf {
    if let Some(xdg) = xdg_config_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return xdg.join(CONFIG_DIR_NAME);
    }
    home.filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join(".config")
        .join(CONFIG_DIR_NAME)
}

/// Atomic TOML persistence manager for global config, profiles, and per-effect presets.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    root: PathBuf,
}

impl ConfigStore {
    /// Creates a [`ConfigStore`] rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Creates a [`ConfigStore`] at [`default_config_dir`].
    pub fn default_location() -> Self {
        Self::new(default_config_dir())
    }

    /// Returns the root directory of this store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Loads `config.toml`, returning [`GlobalConfig::default`] when the file does not exist yet.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, or validating fails.
    pub fn load_global(&self) -> Result<GlobalConfig> {
        let path = self.root.join("config.toml");
        let Some(cfg): Option<GlobalConfig> = read_toml_optional(&path)? else {
            return Ok(GlobalConfig::default());
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Atomically writes `config.toml` after validating it.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation, serialization, or atomic write fails.
    pub fn save_global(&self, config: &GlobalConfig) -> Result<()> {
        config.validate()?;
        write_toml_atomic(&self.root.join("config.toml"), config)
    }

    /// Lists saved profile names in sorted order.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if the `profiles/` directory cannot be read.
    pub fn list_profiles(&self) -> Result<Vec<String>> {
        list_toml_stems(&self.root.join("profiles"))
    }

    /// Loads `profiles/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or parse/validation errors.
    pub fn load_profile(&self, name: &str) -> Result<ProfileConfig> {
        validate_slug("profile", name)?;
        let path = self.profile_path(name);
        let Some(profile): Option<ProfileConfig> = read_toml_optional(&path)? else {
            return Err(ConfigError::NotFound {
                kind: "profile",
                name: name.to_owned(),
            });
        };
        profile.validate()?;
        Ok(profile)
    }

    /// Atomically saves `profiles/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if `name` or `profile` is invalid or writing fails.
    pub fn save_profile(&self, name: &str, profile: &ProfileConfig) -> Result<()> {
        validate_slug("profile", name)?;
        profile.validate()?;
        write_toml_atomic(&self.profile_path(name), profile)
    }

    /// Deletes `profiles/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or I/O errors.
    pub fn delete_profile(&self, name: &str) -> Result<()> {
        validate_slug("profile", name)?;
        let path = self.profile_path(name);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == ErrorKind::NotFound => Err(ConfigError::NotFound {
                kind: "profile",
                name: name.to_owned(),
            }),
            Err(source) => Err(ConfigError::Io { path, source }),
        }
    }

    /// Lists saved preset names for `effect` under `presets/<effect>/`.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`] or [`ConfigError::Io`].
    pub fn list_presets(&self, effect: &str) -> Result<Vec<String>> {
        validate_slug("effect", effect)?;
        list_toml_stems(&self.root.join("presets").join(effect))
    }

    /// Loads `presets/<effect>/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or parse/validation errors.
    pub fn load_preset(&self, effect: &str, name: &str) -> Result<EffectPresetConfig> {
        validate_slug("effect", effect)?;
        validate_slug("preset", name)?;
        let path = self.preset_path(effect, name);
        let Some(preset): Option<EffectPresetConfig> = read_toml_optional(&path)? else {
            return Err(ConfigError::NotFound {
                kind: "preset",
                name: format!("{effect}/{name}"),
            });
        };
        validate_preset_effect(effect, &preset)?;
        Ok(preset)
    }

    /// Atomically saves `presets/<effect>/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if names or preset effect are invalid or writing fails.
    pub fn save_preset(&self, effect: &str, name: &str, preset: &EffectPresetConfig) -> Result<()> {
        validate_slug("effect", effect)?;
        validate_slug("preset", name)?;
        validate_preset_effect(effect, preset)?;
        write_toml_atomic(&self.preset_path(effect, name), preset)
    }

    fn profile_path(&self, name: &str) -> PathBuf {
        self.root.join("profiles").join(format!("{name}.toml"))
    }

    fn preset_path(&self, effect: &str, name: &str) -> PathBuf {
        self.root
            .join("presets")
            .join(effect)
            .join(format!("{name}.toml"))
    }
}

/// Validates a safe single-segment identifier (prevents path traversal).
///
/// # Errors
/// Returns [`ConfigError::InvalidName`] if `name` is empty, contains traversal segments, or
/// includes disallowed characters.
pub fn validate_slug(kind: &'static str, name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(ConfigError::InvalidName {
            kind,
            name: name.to_owned(),
            reason: "name must not be empty",
        });
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(ConfigError::InvalidName {
            kind,
            name: name.to_owned(),
            reason: "name must not contain path traversal segments",
        });
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ConfigError::InvalidName {
            kind,
            name: name.to_owned(),
            reason: "only ASCII letters, digits, '-', '_', and '.' are allowed",
        });
    }
    Ok(())
}

fn validate_preset_effect(effect: &str, preset: &EffectPresetConfig) -> Result<()> {
    if preset.effect != effect {
        return Err(ConfigError::Validation(format!(
            "preset effect {:?} does not match expected effect {:?}",
            preset.effect, effect
        )));
    }
    Ok(())
}

fn read_toml_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let parsed = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(Some(parsed))
}

fn write_toml_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let rendered = toml::to_string_pretty(value)?;
    let mut temp = NamedTempFile::new_in(parent).map_err(|source| ConfigError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    temp.write_all(rendered.as_bytes())
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    temp.as_file()
        .sync_all()
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    temp.persist(path).map_err(|err| ConfigError::Io {
        path: path.to_path_buf(),
        source: err.error,
    })?;
    Ok(())
}

fn list_toml_stems(dir: &Path) -> Result<Vec<String>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_config_dir_ignores_relative_xdg_config_home() {
        assert_eq!(
            resolve_config_dir(
                Some(OsStr::new("/custom/xdg")),
                Some(OsStr::new("/home/alice")),
            ),
            PathBuf::from("/custom/xdg/klang")
        );
        assert_eq!(
            resolve_config_dir(
                Some(OsStr::new("relative/xdg")),
                Some(OsStr::new("/home/alice")),
            ),
            PathBuf::from("/home/alice/.config/klang")
        );
        assert_eq!(
            resolve_config_dir(Some(OsStr::new("")), Some(OsStr::new("/home/alice"))),
            PathBuf::from("/home/alice/.config/klang")
        );
    }

    #[test]
    fn store_propagates_non_not_found_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        // Use a regular file as the store root so accessing children fails with ENOTDIR
        // (works reliably even if tests run as root).
        let file_root = dir.path().join("not-a-dir");
        fs::write(&file_root, "blocker").unwrap();
        let store = ConfigStore::new(&file_root);

        assert!(matches!(store.load_global(), Err(ConfigError::Io { .. })));
        assert!(matches!(
            store.load_profile("default"),
            Err(ConfigError::Io { .. })
        ));
        assert!(matches!(
            store.delete_profile("default"),
            Err(ConfigError::Io { .. })
        ));
        assert!(matches!(store.list_profiles(), Err(ConfigError::Io { .. })));
        assert!(matches!(
            store.load_preset("gain", "pad"),
            Err(ConfigError::Io { .. })
        ));
        assert!(matches!(
            store.list_presets("gain"),
            Err(ConfigError::Io { .. })
        ));
    }

    #[test]
    fn preset_rejects_mismatched_effect_on_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());

        let mismatched = EffectPresetConfig {
            effect: "compressor".to_owned(),
            description: None,
            params: toml::Table::new(),
        };
        assert!(matches!(
            store.save_preset("gain", "vocal", &mismatched),
            Err(ConfigError::Validation(_))
        ));

        // Manually write a preset with a mismatched `effect` field on disk.
        let path = dir.path().join("presets/gain/tampered.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "effect = \"compressor\"\n").unwrap();
        assert!(matches!(
            store.load_preset("gain", "tampered"),
            Err(ConfigError::Validation(_))
        ));
    }
}
