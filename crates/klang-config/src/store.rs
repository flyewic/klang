//! Atomic TOML file store under `$XDG_CONFIG_HOME/klang/`.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use crate::error::{ConfigError, Result};
use crate::fs::{
    ensure_writable_target, list_toml_stems, map_io_or_readonly, read_toml_optional, validate_slug,
    write_toml_atomic,
};
use crate::midi::MidiConfig;
use crate::model::{EffectPresetConfig, GlobalConfig, ProfileConfig};
use crate::{CONFIG_DIR_NAME, SYSTEM_CONFIG_DIR};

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
    fallback_root: Option<PathBuf>,
}

impl ConfigStore {
    /// Creates a [`ConfigStore`] rooted at `root` with no fallback directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            fallback_root: None,
        }
    }

    /// Creates a [`ConfigStore`] rooted at `root` with a read-only `fallback_root`
    /// (typically `/etc/klang`).
    pub fn with_fallback(root: impl Into<PathBuf>, fallback_root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            fallback_root: Some(fallback_root.into()),
        }
    }

    /// Creates a [`ConfigStore`] at [`default_config_dir`] with [`SYSTEM_CONFIG_DIR`] (`/etc/klang`)
    /// as read-only fallback.
    pub fn default_location() -> Self {
        Self::with_fallback(default_config_dir(), SYSTEM_CONFIG_DIR)
    }

    /// Returns the primary root directory of this store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the optional read-only fallback directory of this store.
    pub fn fallback_root(&self) -> Option<&Path> {
        self.fallback_root.as_deref()
    }

    /// Loads `config.toml`, checking the primary root first and then the fallback root.
    /// Returns [`GlobalConfig::default`] when the file does not exist in either location.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, or validating fails.
    pub fn load_global(&self) -> Result<GlobalConfig> {
        let Some(cfg) = self.read_with_fallback::<GlobalConfig>(Path::new("config.toml"))? else {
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

    /// Loads `midi.toml`, checking the primary root first and then the fallback root.
    /// Returns [`MidiConfig::default`] when the file does not exist in either location.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, or validating fails.
    pub fn load_midi(&self) -> Result<MidiConfig> {
        let Some(cfg) = self.read_with_fallback::<MidiConfig>(Path::new("midi.toml"))? else {
            return Ok(MidiConfig::default());
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Atomically writes `midi.toml` after validating it.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation, serialization, or atomic write fails.
    pub fn save_midi(&self, config: &MidiConfig) -> Result<()> {
        config.validate()?;
        write_toml_atomic(&self.root.join("midi.toml"), config)
    }

    /// Lists saved profile names across primary and fallback directories in sorted order.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if a `profiles/` directory cannot be read.
    pub fn list_profiles(&self) -> Result<Vec<String>> {
        self.list_merged_stems(Path::new("profiles"))
    }

    /// Loads `profiles/<name>.toml`, checking primary root first and then fallback root.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or parse/validation errors.
    pub fn load_profile(&self, name: &str) -> Result<ProfileConfig> {
        validate_slug("profile", name)?;
        let rel = PathBuf::from("profiles").join(format!("{name}.toml"));
        let Some(profile) = self.read_with_fallback::<ProfileConfig>(&rel)? else {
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
    /// Returns [`ConfigError`] if `name` or `profile` is invalid, read-only, or writing fails.
    pub fn save_profile(&self, name: &str, profile: &ProfileConfig) -> Result<()> {
        validate_slug("profile", name)?;
        profile.validate()?;
        write_toml_atomic(&self.profile_path(name), profile)
    }

    /// Deletes `profiles/<name>.toml` from the primary root.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], [`ConfigError::ReadOnly`],
    /// or I/O errors.
    pub fn delete_profile(&self, name: &str) -> Result<()> {
        validate_slug("profile", name)?;
        let path = self.profile_path(name);
        ensure_writable_target(&path)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == ErrorKind::NotFound => {
                if let Some(fallback) = &self.fallback_root {
                    let fb_path = fallback.join("profiles").join(format!("{name}.toml"));
                    if fb_path.exists() {
                        return Err(ConfigError::ReadOnly {
                            path: fb_path,
                            reason: "profile is defined in system fallback config and cannot be deleted",
                        });
                    }
                }
                Err(ConfigError::NotFound {
                    kind: "profile",
                    name: name.to_owned(),
                })
            }
            Err(source) => Err(map_io_or_readonly(
                &path,
                source,
                "filesystem or directory is read-only",
            )),
        }
    }

    /// Lists saved preset names for `effect` under `presets/<effect>/` across primary and fallback.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`] or [`ConfigError::Io`].
    pub fn list_presets(&self, effect: &str) -> Result<Vec<String>> {
        validate_slug("effect", effect)?;
        self.list_merged_stems(&PathBuf::from("presets").join(effect))
    }

    /// Loads `presets/<effect>/<name>.toml`, checking primary root first and then fallback root.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or parse/validation errors.
    pub fn load_preset(&self, effect: &str, name: &str) -> Result<EffectPresetConfig> {
        validate_slug("effect", effect)?;
        validate_slug("preset", name)?;
        let rel = PathBuf::from("presets")
            .join(effect)
            .join(format!("{name}.toml"));
        let Some(preset) = self.read_with_fallback::<EffectPresetConfig>(&rel)? else {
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

    fn read_with_fallback<T: DeserializeOwned>(&self, rel_path: &Path) -> Result<Option<T>> {
        if let Some(parsed) = read_toml_optional(&self.root.join(rel_path))? {
            return Ok(Some(parsed));
        }
        match &self.fallback_root {
            Some(fallback) => read_toml_optional(&fallback.join(rel_path)),
            None => Ok(None),
        }
    }

    fn list_merged_stems(&self, rel_dir: &Path) -> Result<Vec<String>> {
        let mut names = list_toml_stems(&self.root.join(rel_dir))?;
        if let Some(fallback) = &self.fallback_root {
            names.extend(list_toml_stems(&fallback.join(rel_dir))?);
            names.sort();
            names.dedup();
        }
        Ok(names)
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

fn validate_preset_effect(effect: &str, preset: &EffectPresetConfig) -> Result<()> {
    if preset.effect != effect {
        return Err(ConfigError::Validation(format!(
            "preset effect {:?} does not match expected effect {:?}",
            preset.effect, effect
        )));
    }
    Ok(())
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

        let path = dir.path().join("presets/gain/tampered.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "effect = \"compressor\"\n").unwrap();
        assert!(matches!(
            store.load_preset("gain", "tampered"),
            Err(ConfigError::Validation(_))
        ));
    }

    #[test]
    fn fallback_store_reads_system_files_and_prefers_primary() {
        let primary_dir = tempfile::tempdir().unwrap();
        let fallback_dir = tempfile::tempdir().unwrap();

        let fallback_store = ConfigStore::new(fallback_dir.path());
        fallback_store
            .save_global(&GlobalConfig {
                default_profile: "system-default".to_owned(),
                max_gain_db: 3.0,
                ..GlobalConfig::default()
            })
            .unwrap();
        fallback_store
            .save_profile("system-default", &ProfileConfig::default())
            .unwrap();
        fallback_store
            .save_profile("shared", &ProfileConfig::default())
            .unwrap();

        let store = ConfigStore::with_fallback(primary_dir.path(), fallback_dir.path());
        assert_eq!(
            store.load_global().unwrap().default_profile,
            "system-default"
        );
        assert_eq!(
            store.list_profiles().unwrap(),
            vec!["shared".to_owned(), "system-default".to_owned()]
        );
        assert!(store.load_profile("system-default").is_ok());

        assert!(matches!(
            store.delete_profile("system-default"),
            Err(ConfigError::ReadOnly { .. })
        ));

        store
            .save_global(&GlobalConfig {
                default_profile: "user-override".to_owned(),
                max_gain_db: 6.0,
                ..GlobalConfig::default()
            })
            .unwrap();
        assert_eq!(
            store.load_global().unwrap().default_profile,
            "user-override"
        );
    }

    #[cfg(unix)]
    #[test]
    fn readonly_symlink_blocks_overwrite_and_delete() {
        use std::os::unix::fs::PermissionsExt as _;

        let store_dir = tempfile::tempdir().unwrap();
        let nix_store_sim = tempfile::tempdir().unwrap();

        let ro_target = nix_store_sim.path().join("gaming.toml");
        fs::write(&ro_target, "virtual_nodes = []\nrules = []\n").unwrap();
        fs::set_permissions(&ro_target, fs::Permissions::from_mode(0o444)).unwrap();

        let profiles_dir = store_dir.path().join("profiles");
        fs::create_dir_all(&profiles_dir).unwrap();
        std::os::unix::fs::symlink(&ro_target, profiles_dir.join("gaming.toml")).unwrap();

        let store = ConfigStore::new(store_dir.path());
        assert!(store.load_profile("gaming").is_ok());
        assert!(matches!(
            store.save_profile("gaming", &ProfileConfig::default()),
            Err(ConfigError::ReadOnly { .. })
        ));
        assert!(matches!(
            store.delete_profile("gaming"),
            Err(ConfigError::ReadOnly { .. })
        ));
    }
}
