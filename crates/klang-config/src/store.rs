//! Atomic TOML file store under `$XDG_CONFIG_HOME/klang/`.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;

use crate::CONFIG_DIR_NAME;
use crate::error::{ConfigError, Result};
use crate::model::{EffectPresetConfig, GlobalConfig, ProfileConfig};

/// Returns the default Klang configuration root (`$XDG_CONFIG_HOME/klang` or `~/.config/klang`).
pub fn default_config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join(CONFIG_DIR_NAME);
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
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
        if !path.exists() {
            return Ok(GlobalConfig::default());
        }
        let cfg: GlobalConfig = read_toml(&path)?;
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
        if !path.exists() {
            return Err(ConfigError::NotFound {
                kind: "profile",
                name: name.to_owned(),
            });
        }
        let profile: ProfileConfig = read_toml(&path)?;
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
        if !path.exists() {
            return Err(ConfigError::NotFound {
                kind: "profile",
                name: name.to_owned(),
            });
        }
        fs::remove_file(&path).map_err(|source| ConfigError::Io { path, source })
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
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or parse errors.
    pub fn load_preset(&self, effect: &str, name: &str) -> Result<EffectPresetConfig> {
        validate_slug("effect", effect)?;
        validate_slug("preset", name)?;
        let path = self.preset_path(effect, name);
        if !path.exists() {
            return Err(ConfigError::NotFound {
                kind: "preset",
                name: format!("{effect}/{name}"),
            });
        }
        read_toml(&path)
    }

    /// Atomically saves `presets/<effect>/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if names are invalid or writing fails.
    pub fn save_preset(&self, effect: &str, name: &str, preset: &EffectPresetConfig) -> Result<()> {
        validate_slug("effect", effect)?;
        validate_slug("preset", name)?;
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

fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&raw).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })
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
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    let entries = fs::read_dir(dir).map_err(|source| ConfigError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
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
