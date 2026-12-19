//! Atomic TOML file store under `$XDG_CONFIG_HOME/klang/`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;

use crate::bundle::{
    SETTINGS_BUNDLE_VERSION, SettingsBundle, SettingsImportMode, SettingsImportReport,
};
use crate::devices::DevicesConfig;
use crate::error::{ConfigError, Result};
use crate::fs::{
    StagedToml, ensure_writable_target, list_toml_stems, map_io_or_readonly, read_toml_optional,
    stage_raw, validate_slug, write_toml_atomic,
};
use crate::midi::{MidiConfig, MidiSurfaceConfig};
use crate::model::{ChainPresetConfig, EffectPresetConfig, GlobalConfig, ProfileConfig};
use crate::{CONFIG_DIR_NAME, SYSTEM_CONFIG_DIR};

/// Returns the default Klang configuration root (`$XDG_CONFIG_HOME/klang` or `~/.config/klang`).
///
/// Relative `XDG_CONFIG_HOME` values are ignored per the XDG Base Directory Specification.
pub fn default_config_dir() -> PathBuf {
    resolve_default_config_dir(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// Resolves the Klang configuration root from an explicit CLI override, `$KLANG_CONFIG_DIR`,
/// or [`default_config_dir`].
pub fn resolve_config_dir(cli: Option<PathBuf>) -> PathBuf {
    cli.filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("KLANG_CONFIG_DIR")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        })
        .unwrap_or_else(default_config_dir)
}

fn resolve_default_config_dir(xdg_config_home: Option<&OsStr>, home: Option<&OsStr>) -> PathBuf {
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

    /// Creates a [`ConfigStore`] from an explicit CLI override or `$KLANG_CONFIG_DIR` (without
    /// system fallback), or [`Self::default_location`] when neither is set.
    pub fn from_env_or_default(cli: Option<PathBuf>) -> Self {
        cli.filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                std::env::var_os("KLANG_CONFIG_DIR")
                    .map(PathBuf::from)
                    .filter(|p| !p.as_os_str().is_empty())
            })
            .map_or_else(Self::default_location, Self::new)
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
        self.load_default(Path::new("config.toml"), GlobalConfig::validate)
    }

    /// Atomically writes `config.toml` after validating it.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation, serialization, or atomic write fails.
    pub fn save_global(&self, config: &GlobalConfig) -> Result<()> {
        Self::save_named(
            &[],
            &self.root.join("config.toml"),
            config,
            GlobalConfig::validate,
        )
    }

    /// Loads `midi.toml`, checking the primary root first and then the fallback root.
    /// Returns [`MidiConfig::default`] when the file does not exist in either location.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, or validating fails.
    pub fn load_midi(&self) -> Result<MidiConfig> {
        self.load_default(Path::new("midi.toml"), MidiConfig::validate)
    }

    /// Atomically writes `midi.toml` after validating it.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation, serialization, or atomic write fails.
    pub fn save_midi(&self, config: &MidiConfig) -> Result<()> {
        Self::save_named(
            &[],
            &self.root.join("midi.toml"),
            config,
            MidiConfig::validate,
        )
    }

    /// Loads `devices.toml`, checking the primary root first and then the fallback root.
    /// Returns [`DevicesConfig::default`] when the file does not exist in either location.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, or validating fails.
    pub fn load_devices(&self) -> Result<DevicesConfig> {
        self.load_default(Path::new("devices.toml"), DevicesConfig::validate)
    }

    /// Atomically writes `devices.toml` after validating it.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation, serialization, or atomic write fails.
    pub fn save_devices(&self, config: &DevicesConfig) -> Result<()> {
        Self::save_named(
            &[],
            &self.root.join("devices.toml"),
            config,
            DevicesConfig::validate,
        )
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
        self.load_required(&rel, "profile", name.to_owned(), ProfileConfig::validate)
    }

    /// Atomically saves `profiles/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if `name` or `profile` is invalid, read-only, or writing fails.
    pub fn save_profile(&self, name: &str, profile: &ProfileConfig) -> Result<()> {
        Self::save_named(
            &[("profile", name)],
            &self.profile_path(name),
            profile,
            ProfileConfig::validate,
        )
    }

    /// Deletes `profiles/<name>.toml` from the primary root.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], [`ConfigError::ReadOnly`],
    /// or I/O errors.
    pub fn delete_profile(&self, name: &str) -> Result<()> {
        validate_slug("profile", name)?;
        let rel = PathBuf::from("profiles").join(format!("{name}.toml"));
        self.delete_named(
            "profile",
            name.to_owned(),
            &rel,
            "profile is defined in system fallback config and cannot be deleted",
        )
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
        self.load_required(&rel, "preset", format!("{effect}/{name}"), |preset| {
            validate_preset_effect(effect, preset)
        })
    }

    /// Atomically saves `presets/<effect>/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if names or preset effect are invalid or writing fails.
    pub fn save_preset(&self, effect: &str, name: &str, preset: &EffectPresetConfig) -> Result<()> {
        Self::save_named(
            &[("effect", effect), ("preset", name)],
            &self.preset_path(effect, name),
            preset,
            |preset| validate_preset_effect(effect, preset),
        )
    }

    /// Deletes `presets/<effect>/<name>.toml` from the primary root.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], [`ConfigError::ReadOnly`],
    /// or I/O errors.
    pub fn delete_preset(&self, effect: &str, name: &str) -> Result<()> {
        validate_slug("effect", effect)?;
        validate_slug("preset", name)?;
        let rel = PathBuf::from("presets")
            .join(effect)
            .join(format!("{name}.toml"));
        self.delete_named(
            "preset",
            format!("{effect}/{name}"),
            &rel,
            "preset is defined in system fallback config and cannot be deleted",
        )
    }

    /// Lists effect subdirectories present under `presets/` across primary and fallback roots.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if a `presets/` directory cannot be read.
    pub fn list_preset_effects(&self) -> Result<Vec<String>> {
        let mut effects = list_subdir_names(&self.root.join("presets"))?;
        if let Some(fallback) = &self.fallback_root {
            effects.extend(list_subdir_names(&fallback.join("presets"))?);
            effects.sort();
            effects.dedup();
        }
        Ok(effects)
    }

    fn chain_preset_path(&self, name: &str) -> PathBuf {
        self.root.join("chains").join(format!("{name}.toml"))
    }

    /// Lists saved whole-chain preset names under `chains/` across primary and fallback roots.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] if a `chains/` directory cannot be read.
    pub fn list_chain_presets(&self) -> Result<Vec<String>> {
        let mut names = list_toml_stems(&self.root.join("chains"))?;
        if let Some(fallback) = &self.fallback_root {
            names.extend(list_toml_stems(&fallback.join("chains"))?);
            names.sort();
            names.dedup();
        }
        Ok(names)
    }

    /// Loads and validates `chains/<name>.toml` (checking fallback root if absent in primary).
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], or parse/validation errors.
    pub fn load_chain_preset(&self, name: &str) -> Result<ChainPresetConfig> {
        validate_slug("chain", name)?;
        let rel = PathBuf::from("chains").join(format!("{name}.toml"));
        self.load_required(&rel, "chain", name.to_owned(), ChainPresetConfig::validate)
    }

    /// Atomically saves `chains/<name>.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if `name` or slots are invalid or writing fails.
    pub fn save_chain_preset(&self, name: &str, preset: &ChainPresetConfig) -> Result<()> {
        Self::save_named(
            &[("chain", name)],
            &self.chain_preset_path(name),
            preset,
            ChainPresetConfig::validate,
        )
    }

    /// Deletes `chains/<name>.toml` from the primary root.
    ///
    /// # Errors
    /// Returns [`ConfigError::InvalidName`], [`ConfigError::NotFound`], [`ConfigError::ReadOnly`],
    /// or I/O errors.
    pub fn delete_chain_preset(&self, name: &str) -> Result<()> {
        validate_slug("chain", name)?;
        let rel = PathBuf::from("chains").join(format!("{name}.toml"));
        self.delete_named(
            "chain",
            name.to_owned(),
            &rel,
            "chain preset is defined in system fallback config and cannot be deleted",
        )
    }

    /// Discovers declarative MIDI controller surface templates from
    /// `$XDG_CONFIG_HOME/klang/midi-templates/*.toml` (and `/etc/klang/midi-templates/` fallback).
    ///
    /// Primary-root files override fallback files with the same file stem. Malformed or invalid
    /// files are skipped and reported in the returned warnings list so one broken file never
    /// blocks loading the rest.
    pub fn discover_midi_templates(&self) -> (Vec<MidiSurfaceConfig>, Vec<String>) {
        let mut warnings = Vec::new();
        let stems = match self.list_merged_stems(Path::new("midi-templates")) {
            Ok(stems) => stems,
            Err(err) => {
                warnings.push(format!("could not list midi-templates: {err}"));
                return (Vec::new(), warnings);
            }
        };
        let mut loaded = Vec::with_capacity(stems.len());
        for stem in stems {
            if let Err(err) = validate_slug("midi-template", &stem) {
                warnings.push(format!("skipping midi-template {stem:?}: {err}"));
                continue;
            }
            let rel = PathBuf::from("midi-templates").join(format!("{stem}.toml"));
            match self.read_with_fallback::<MidiSurfaceConfig>(&rel) {
                Ok(Some(mut cfg)) => {
                    if cfg.id.is_empty() {
                        cfg.id.clone_from(&stem);
                    }
                    if let Err(err) = cfg.validate() {
                        warnings.push(format!("skipping invalid midi-template {stem:?}: {err}"));
                        continue;
                    }
                    loaded.push(cfg);
                }
                Ok(None) => {}
                Err(err) => {
                    warnings.push(format!("skipping malformed midi-template {stem:?}: {err}"));
                }
            }
        }
        (loaded, warnings)
    }

    /// Exports a saved profile as pretty-printed TOML.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if the profile cannot be loaded or serialized.
    pub fn export_profile_toml(&self, name: &str) -> Result<String> {
        let profile = self.load_profile(name)?;
        Ok(toml::to_string_pretty(&profile)?)
    }

    /// Parses, validates, and atomically saves a standalone profile TOML under `name`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if `name` is invalid, TOML parsing/validation fails, or write fails.
    pub fn import_profile_toml(&self, name: &str, raw_toml: &str) -> Result<ProfileConfig> {
        validate_slug("profile", name)?;
        let profile: ProfileConfig = toml::from_str(raw_toml)
            .map_err(|err| ConfigError::Validation(format!("invalid profile TOML: {err}")))?;
        profile.validate()?;
        self.save_profile(name, &profile)?;
        Ok(profile)
    }

    /// Exports the full configuration store (`config.toml`, `profiles/`, `presets/`, `midi.toml`)
    /// into a versioned [`SettingsBundle`].
    ///
    /// # Errors
    /// Returns [`ConfigError`] if any config file fails to read or validate.
    pub fn export_bundle(&self) -> Result<SettingsBundle> {
        let global = self.load_optional(Path::new("config.toml"), GlobalConfig::validate)?;

        let mut profiles = BTreeMap::new();
        for name in self.list_profiles()? {
            let profile = self.load_profile(&name)?;
            profiles.insert(name, profile);
        }

        let mut presets = BTreeMap::new();
        for effect in self.list_preset_effects()? {
            let mut by_name = BTreeMap::new();
            for name in self.list_presets(&effect)? {
                let preset = self.load_preset(&effect, &name)?;
                by_name.insert(name, preset);
            }
            if !by_name.is_empty() {
                presets.insert(effect, by_name);
            }
        }

        let mut chains = BTreeMap::new();
        for name in self.list_chain_presets()? {
            let chain = self.load_chain_preset(&name)?;
            chains.insert(name, chain);
        }

        let midi = self.load_optional(Path::new("midi.toml"), MidiConfig::validate)?;
        let devices = self.load_optional(Path::new("devices.toml"), DevicesConfig::validate)?;

        Ok(SettingsBundle {
            version: SETTINGS_BUNDLE_VERSION,
            global,
            profiles,
            presets,
            chains,
            midi,
            devices,
        })
    }

    /// Exports the full configuration store as pretty-printed TOML.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading or serialization fails.
    pub fn export_bundle_toml(&self) -> Result<String> {
        self.export_bundle()?.to_toml_pretty()
    }

    /// Validates and imports a [`SettingsBundle`] into this store using `mode`.
    ///
    /// All entries in `bundle` are validated before any file is written.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if validation fails or writing to the primary root fails.
    pub fn import_bundle(
        &self,
        bundle: &SettingsBundle,
        mode: SettingsImportMode,
    ) -> Result<SettingsImportReport> {
        bundle.validate()?;
        if mode == SettingsImportMode::Replace {
            return self.import_bundle_replace(bundle);
        }

        let mut report = SettingsImportReport::default();
        if let Some(global) = &bundle.global {
            self.save_global(global)?;
            report.global_updated = true;
        }
        if let Some(midi) = &bundle.midi {
            self.save_midi(midi)?;
            report.midi_updated = true;
        }
        if let Some(devices) = &bundle.devices {
            self.save_devices(devices)?;
            report.devices_updated = true;
        }
        for (name, profile) in &bundle.profiles {
            self.save_profile(name, profile)?;
            report.profiles_imported.push(name.clone());
        }
        for (effect, entries) in &bundle.presets {
            for (name, preset) in entries {
                self.save_preset(effect, name, preset)?;
                report.presets_imported.push(format!("{effect}/{name}"));
            }
        }
        for (name, chain) in &bundle.chains {
            self.save_chain_preset(name, chain)?;
        }

        Ok(report)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "transactional replace performs validation, staging, backup, commit, and rollback"
    )]
    fn import_bundle_replace(&self, bundle: &SettingsBundle) -> Result<SettingsImportReport> {
        let mut report = SettingsImportReport::default();
        let mut deletes: Vec<PathBuf> = Vec::new();
        let mut writes: Vec<(PathBuf, String)> = Vec::new();

        for existing in list_toml_stems(&self.root.join("profiles"))? {
            if !bundle.profiles.contains_key(&existing) {
                let path = self.root.join("profiles").join(format!("{existing}.toml"));
                match ensure_writable_target(&path) {
                    Ok(()) => deletes.push(path),
                    Err(ConfigError::ReadOnly { path, reason }) => {
                        report.warnings.push(format!(
                            "could not remove read-only profile {existing:?} ({}): {reason}",
                            path.display()
                        ));
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        for effect in list_subdir_names(&self.root.join("presets"))? {
            for existing in list_toml_stems(&self.root.join("presets").join(&effect))? {
                let keep = bundle
                    .presets
                    .get(&effect)
                    .is_some_and(|m| m.contains_key(&existing));
                if !keep {
                    let path = self.preset_path(&effect, &existing);
                    match ensure_writable_target(&path) {
                        Ok(()) => deletes.push(path),
                        Err(ConfigError::ReadOnly { path, reason }) => {
                            report.warnings.push(format!(
                                "could not remove read-only preset {effect}/{existing} ({}): {reason}",
                                path.display()
                            ));
                        }
                        Err(err) => return Err(err),
                    }
                }
            }
        }
        for existing in list_toml_stems(&self.root.join("chains"))? {
            if !bundle.chains.contains_key(&existing) {
                let path = self.chain_preset_path(&existing);
                match ensure_writable_target(&path) {
                    Ok(()) => deletes.push(path),
                    Err(ConfigError::ReadOnly { path, reason }) => {
                        report.warnings.push(format!(
                            "could not remove read-only chain preset {existing:?} ({}): {reason}",
                            path.display()
                        ));
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        if let Some(global) = &bundle.global {
            global.validate()?;
            writes.push((
                self.root.join("config.toml"),
                toml::to_string_pretty(global)?,
            ));
        }
        if let Some(midi) = &bundle.midi {
            midi.validate()?;
            writes.push((self.root.join("midi.toml"), toml::to_string_pretty(midi)?));
        }
        if let Some(devices) = &bundle.devices {
            devices.validate()?;
            writes.push((
                self.root.join("devices.toml"),
                toml::to_string_pretty(devices)?,
            ));
        }
        let devices_path = self.root.join("devices.toml");
        let mut clear_devices = bundle.devices.is_none() && devices_path.exists();
        if clear_devices {
            match ensure_writable_target(&devices_path) {
                Ok(()) => {
                    let defaults = DevicesConfig::default();
                    defaults.validate()?;
                    writes.push((devices_path, toml::to_string_pretty(&defaults)?));
                }
                Err(ConfigError::ReadOnly { path, reason }) => {
                    report.warnings.push(format!(
                        "could not clear read-only devices.toml ({}): {reason}",
                        path.display()
                    ));
                    clear_devices = false;
                }
                Err(err) => return Err(err),
            }
        }
        for (name, profile) in &bundle.profiles {
            validate_slug("profile", name)?;
            profile.validate()?;
            writes.push((self.profile_path(name), toml::to_string_pretty(profile)?));
        }
        for (effect, entries) in &bundle.presets {
            validate_slug("effect", effect)?;
            for (name, preset) in entries {
                validate_slug("preset", name)?;
                validate_preset_effect(effect, preset)?;
                writes.push((
                    self.preset_path(effect, name),
                    toml::to_string_pretty(preset)?,
                ));
            }
        }
        for (name, chain) in &bundle.chains {
            validate_slug("chain", name)?;
            chain.validate()?;
            writes.push((self.chain_preset_path(name), toml::to_string_pretty(chain)?));
        }

        // Preflight every destination before any deletion or overwrite, including read-only
        // symlinks, and reject anomalous non-file targets.
        for (path, _) in &writes {
            ensure_writable_target(path)?;
            if let Ok(meta) = fs::symlink_metadata(path)
                && !meta.file_type().is_symlink()
                && !meta.is_file()
            {
                return Err(ConfigError::Validation(format!(
                    "config target {} is not a regular file",
                    path.display()
                )));
            }
        }

        // Stage every new file (serialized and synced in its destination directory) before
        // touching existing files.
        let mut staged: Vec<(PathBuf, StagedToml)> = Vec::with_capacity(writes.len());
        for (path, rendered) in &writes {
            staged.push((path.clone(), stage_raw(path, rendered)?));
        }

        // Move existing affected files aside so a failed commit can restore them.
        let mut backups = Vec::new();
        let affected = deletes
            .iter()
            .map(PathBuf::as_path)
            .chain(writes.iter().map(|(path, _)| path.as_path()));
        for path in affected {
            match backup_target(path) {
                Ok(Some(backup)) => backups.push(backup),
                Ok(None) => {}
                Err(err) => {
                    restore_backups(&backups);
                    return Err(err);
                }
            }
        }

        let mut committed = Vec::new();
        for (path, staged_file) in staged {
            if let Err(err) = staged_file.commit() {
                rollback_import(&committed, &backups);
                return Err(err);
            }
            committed.push(path);
        }
        for backup in &backups {
            let _removed_backup = fs::remove_file(&backup.backup);
        }

        report.global_updated = bundle.global.is_some();
        report.midi_updated = bundle.midi.is_some();
        report.devices_updated = bundle.devices.is_some() || clear_devices;
        report.profiles_imported = bundle.profiles.keys().cloned().collect();
        for (effect, entries) in &bundle.presets {
            for name in entries.keys() {
                report.presets_imported.push(format!("{effect}/{name}"));
            }
        }
        Ok(report)
    }

    /// Parses, validates, and imports a TOML-encoded [`SettingsBundle`] into this store.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if parsing, validation, or atomic write fails.
    pub fn import_bundle_toml(
        &self,
        raw_toml: &str,
        mode: SettingsImportMode,
    ) -> Result<SettingsImportReport> {
        let bundle = SettingsBundle::from_toml_str(raw_toml)?;
        self.import_bundle(&bundle, mode)
    }

    /// Lists theme files in `themes/` under the root and, for IDs the root does not have, under
    /// the fallback root. Invalid files are included with their error.
    pub fn discover_themes(&self) -> Vec<crate::DiscoveredThemeFile> {
        let system = self
            .fallback_root
            .as_ref()
            .map(|f| f.join(crate::THEMES_DIR));
        crate::discover_theme_files(&self.root.join(crate::THEMES_DIR), system.as_deref())
    }

    /// Loads `gui.toml` (local `klang-gui` state), checking the primary root first and then the
    /// fallback root. Returns the default when the file does not exist in either location.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading or parsing fails.
    pub fn load_gui_state(&self) -> Result<crate::GuiStateConfig> {
        Ok(self
            .read_with_fallback::<crate::GuiStateConfig>(Path::new("gui.toml"))?
            .unwrap_or_default())
    }

    /// Atomically writes `gui.toml`. Refuses to replace a read-only (e.g. Nix-managed) file.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if serialization or the atomic write fails.
    pub fn save_gui_state(&self, state: &crate::GuiStateConfig) -> Result<()> {
        write_toml_atomic(&self.root.join("gui.toml"), state)
    }

    fn load_optional<T: DeserializeOwned>(
        &self,
        rel_path: &Path,
        validate: impl FnOnce(&T) -> Result<()>,
    ) -> Result<Option<T>> {
        let Some(config) = self.read_with_fallback::<T>(rel_path)? else {
            return Ok(None);
        };
        validate(&config)?;
        Ok(Some(config))
    }

    fn load_default<T: DeserializeOwned + Default>(
        &self,
        rel_path: &Path,
        validate: impl FnOnce(&T) -> Result<()>,
    ) -> Result<T> {
        Ok(self.load_optional(rel_path, validate)?.unwrap_or_default())
    }

    fn load_required<T: DeserializeOwned>(
        &self,
        rel_path: &Path,
        kind: &'static str,
        name: String,
        validate: impl FnOnce(&T) -> Result<()>,
    ) -> Result<T> {
        self.load_optional(rel_path, validate)?
            .ok_or(ConfigError::NotFound { kind, name })
    }

    fn save_named<T: Serialize>(
        slugs: &[(&'static str, &str)],
        path: &Path,
        value: &T,
        validate: impl FnOnce(&T) -> Result<()>,
    ) -> Result<()> {
        for &(kind, name) in slugs {
            validate_slug(kind, name)?;
        }
        validate(value)?;
        write_toml_atomic(path, value)
    }

    fn delete_named(
        &self,
        kind: &'static str,
        name: String,
        rel_path: &Path,
        fallback_reason: &'static str,
    ) -> Result<()> {
        let path = self.root.join(rel_path);
        ensure_writable_target(&path)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == ErrorKind::NotFound => {
                if let Some(fallback) = &self.fallback_root {
                    let fallback_path = fallback.join(rel_path);
                    if fallback_path.exists() {
                        return Err(ConfigError::ReadOnly {
                            path: fallback_path,
                            reason: fallback_reason,
                        });
                    }
                }
                Err(ConfigError::NotFound { kind, name })
            }
            Err(source) => Err(map_io_or_readonly(
                &path,
                source,
                "filesystem or directory is read-only",
            )),
        }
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

struct BackupTarget {
    original: PathBuf,
    backup: PathBuf,
}

fn backup_target(path: &Path) -> Result<Option<BackupTarget>> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = NamedTempFile::new_in(parent)
        .map_err(|source| map_io_or_readonly(parent, source, "config directory is read-only"))?;
    let backup = temp.path().to_path_buf();
    temp.close().map_err(|source| ConfigError::Io {
        path: backup.clone(),
        source,
    })?;
    fs::rename(path, &backup)
        .map_err(|source| map_io_or_readonly(path, source, "config path is read-only"))?;
    Ok(Some(BackupTarget {
        original: path.to_path_buf(),
        backup,
    }))
}

fn restore_backups(backups: &[BackupTarget]) {
    for backup in backups {
        let _removed_original = fs::remove_file(&backup.original);
        let _restored_backup = fs::rename(&backup.backup, &backup.original);
    }
}

fn rollback_import(committed: &[PathBuf], backups: &[BackupTarget]) {
    for path in committed {
        let _removed_new_file = fs::remove_file(path);
    }
    restore_backups(backups);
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

fn list_subdir_names(dir: &Path) -> Result<Vec<String>> {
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
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(source) => return Err(ConfigError::Io { path, source }),
        };
        if !meta.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str())
            && validate_slug("effect", name).is_ok()
        {
            names.push(name.to_owned());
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
            resolve_default_config_dir(
                Some(OsStr::new("/custom/xdg")),
                Some(OsStr::new("/home/alice")),
            ),
            PathBuf::from("/custom/xdg/klang")
        );
        assert_eq!(
            resolve_default_config_dir(
                Some(OsStr::new("relative/xdg")),
                Some(OsStr::new("/home/alice")),
            ),
            PathBuf::from("/home/alice/.config/klang")
        );
        assert_eq!(
            resolve_default_config_dir(Some(OsStr::new("")), Some(OsStr::new("/home/alice"))),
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

    #[test]
    fn bundle_export_import_merge_and_replace_and_profile_toml() {
        let src_dir = tempfile::tempdir().unwrap();
        let src = ConfigStore::new(src_dir.path());
        src.save_global(&GlobalConfig {
            default_profile: "streaming".to_owned(),
            max_gain_db: 9.0,
            ..GlobalConfig::default()
        })
        .unwrap();
        src.save_profile("streaming", &ProfileConfig::default())
            .unwrap();
        src.save_preset(
            "parametric_eq",
            "hd650",
            &EffectPresetConfig {
                effect: "parametric_eq".to_owned(),
                description: Some("HD650 AutoEQ".to_owned()),
                params: toml::Table::new(),
            },
        )
        .unwrap();

        let exported_toml = src.export_bundle_toml().unwrap();

        let dst_dir = tempfile::tempdir().unwrap();
        let dst = ConfigStore::new(dst_dir.path());
        dst.save_profile("existing", &ProfileConfig::default())
            .unwrap();

        let merge_report = dst
            .import_bundle_toml(&exported_toml, SettingsImportMode::Merge)
            .unwrap();
        assert!(merge_report.global_updated);
        assert_eq!(merge_report.profiles_imported, vec!["streaming"]);
        assert_eq!(merge_report.presets_imported, vec!["parametric_eq/hd650"]);
        assert_eq!(
            dst.list_profiles().unwrap(),
            vec!["existing".to_owned(), "streaming".to_owned()]
        );

        let replace_report = dst
            .import_bundle_toml(&exported_toml, SettingsImportMode::Replace)
            .unwrap();
        assert_eq!(replace_report.profiles_imported, vec!["streaming"]);
        assert_eq!(dst.list_profiles().unwrap(), vec!["streaming".to_owned()]);
        assert_eq!(dst.load_global().unwrap().default_profile, "streaming");

        let profile_toml = dst.export_profile_toml("streaming").unwrap();
        dst.import_profile_toml("streaming-copy", &profile_toml)
            .unwrap();
        assert_eq!(
            dst.list_profiles().unwrap(),
            vec!["streaming".to_owned(), "streaming-copy".to_owned()]
        );
    }

    #[test]
    fn discover_midi_templates_merges_primary_fallback_and_skips_bad_files() {
        let primary = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        fs::create_dir_all(primary.path().join("midi-templates")).unwrap();
        fs::create_dir_all(fallback.path().join("midi-templates")).unwrap();

        fs::write(
            fallback.path().join("midi-templates/board-a.toml"),
            "id = \"board-a\"\nname = \"Fallback Board\"\n",
        )
        .unwrap();
        fs::write(
            fallback.path().join("midi-templates/board-b.toml"),
            "id = \"board-b\"\nname = \"System Only\"\n",
        )
        .unwrap();
        fs::write(
            primary.path().join("midi-templates/board-a.toml"),
            "id = \"board-a\"\nname = \"User Override\"\ndescription = \"Custom\"\n",
        )
        .unwrap();
        fs::write(
            primary.path().join("midi-templates/broken.toml"),
            "not = [valid toml",
        )
        .unwrap();

        let store = ConfigStore::with_fallback(primary.path(), fallback.path());
        let (templates, warnings) = store.discover_midi_templates();
        assert_eq!(warnings.len(), 1);
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0].id, "board-a");
        assert_eq!(templates[0].name, "User Override");
        assert_eq!(templates[0].description.as_deref(), Some("Custom"));
        assert_eq!(templates[1].id, "board-b");
        assert_eq!(templates[1].name, "System Only");
    }

    #[test]
    fn lists_skip_invalid_slug_and_non_regular_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        fs::create_dir_all(dir.path().join("profiles")).unwrap();
        fs::write(dir.path().join("profiles/good.toml"), "rule = []\n").unwrap();
        fs::write(dir.path().join("profiles/Bad Name.toml"), "x = 1\n").unwrap();
        fs::create_dir(dir.path().join("profiles/dir.toml")).unwrap();
        assert_eq!(store.list_profiles().unwrap(), vec!["good"]);

        fs::create_dir_all(dir.path().join("presets/good")).unwrap();
        fs::write(dir.path().join("presets/good/preset.toml"), "x = 1\n").unwrap();
        fs::write(dir.path().join("presets/good/bad name.toml"), "x = 1\n").unwrap();
        fs::create_dir(dir.path().join("presets/Bad Effect")).unwrap();
        assert_eq!(
            store.list_preset_effects().unwrap(),
            vec!["good".to_owned()]
        );
        assert_eq!(
            store.list_presets("good").unwrap(),
            vec!["preset".to_owned()]
        );

        fs::create_dir_all(dir.path().join("chains")).unwrap();
        fs::write(dir.path().join("chains/chain.toml"), "slots = []\n").unwrap();
        fs::write(dir.path().join("chains/Bad Chain.toml"), "slots = []\n").unwrap();
        fs::create_dir(dir.path().join("chains/folder.toml")).unwrap();
        assert_eq!(
            store.list_chain_presets().unwrap(),
            vec!["chain".to_owned()]
        );
    }

    #[test]
    fn deleting_fallback_preset_and_chain_returns_read_only() {
        let primary = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        let fb = ConfigStore::new(fallback.path());
        let preset = EffectPresetConfig {
            effect: "gain".to_owned(),
            description: None,
            params: toml::Table::new(),
        };
        fb.save_preset("gain", "pad", &preset).unwrap();
        fb.save_chain_preset("chain", &ChainPresetConfig::default())
            .unwrap();

        let store = ConfigStore::with_fallback(primary.path(), fallback.path());
        assert!(matches!(
            store.delete_preset("gain", "pad"),
            Err(ConfigError::ReadOnly { .. })
        ));
        assert!(matches!(
            store.delete_chain_preset("chain"),
            Err(ConfigError::ReadOnly { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn replace_import_preflights_read_only_target_and_leaves_old_config_intact() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let old_global = GlobalConfig {
            default_profile: "old".to_owned(),
            ..GlobalConfig::default()
        };
        store.save_global(&old_global).unwrap();
        store
            .save_profile("old", &ProfileConfig::default())
            .unwrap();

        let store_dir = tempfile::tempdir().unwrap();
        let locked = store_dir.path().join("locked.toml");
        fs::write(&locked, "virtual_nodes = []\nrules = []\n").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).unwrap();
        let profiles = dir.path().join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        std::os::unix::fs::symlink(&locked, profiles.join("incoming.toml")).unwrap();

        let mut bundle = SettingsBundle {
            global: Some(GlobalConfig {
                default_profile: "incoming".to_owned(),
                ..GlobalConfig::default()
            }),
            ..SettingsBundle::default()
        };
        bundle
            .profiles
            .insert("incoming".to_owned(), ProfileConfig::default());

        let err = store
            .import_bundle(&bundle, SettingsImportMode::Replace)
            .unwrap_err();
        assert!(matches!(err, ConfigError::ReadOnly { .. }), "{err}");
        assert_eq!(store.load_global().unwrap().default_profile, "old");
        assert!(store.load_profile("old").is_ok());
        assert!(profiles.join("old.toml").exists());
    }

    #[test]
    fn replace_import_ignores_invalid_stray_entries_without_partial_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        store
            .save_profile("old", &ProfileConfig::default())
            .unwrap();
        let profiles = dir.path().join("profiles");
        fs::write(profiles.join("Bad Name.toml"), "x = 1\n").unwrap();
        fs::create_dir(profiles.join("dir.toml")).unwrap();

        let old_effect_dir = dir.path().join("presets/gain");
        fs::create_dir_all(&old_effect_dir).unwrap();
        fs::write(old_effect_dir.join("old.toml"), "effect = \"gain\"\n").unwrap();
        let invalid_effect_dir = dir.path().join("presets/Bad Effect");
        fs::create_dir_all(&invalid_effect_dir).unwrap();
        fs::write(invalid_effect_dir.join("stray.toml"), "x = 1\n").unwrap();

        let mut bundle = SettingsBundle::default();
        bundle
            .profiles
            .insert("fresh".to_owned(), ProfileConfig::default());

        let report = store
            .import_bundle(&bundle, SettingsImportMode::Replace)
            .unwrap();
        assert_eq!(report.warnings.len(), 0);
        assert_eq!(store.list_profiles().unwrap(), vec!["fresh"]);
        assert!(matches!(
            store.load_profile("old"),
            Err(ConfigError::NotFound { .. })
        ));
        assert!(profiles.join("Bad Name.toml").exists());
        assert!(profiles.join("dir.toml").is_dir());
        assert!(!old_effect_dir.join("old.toml").exists());
        assert!(invalid_effect_dir.join("stray.toml").exists());
    }

    #[cfg(unix)]
    #[test]
    fn replace_import_warns_and_succeeds_when_clearing_read_only_devices_toml() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        store
            .save_profile("old", &ProfileConfig::default())
            .unwrap();

        let ro_dir = tempfile::tempdir().unwrap();
        let locked = ro_dir.path().join("devices.toml");
        fs::write(&locked, "").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).unwrap();
        std::os::unix::fs::symlink(&locked, dir.path().join("devices.toml")).unwrap();

        let mut bundle = SettingsBundle::default();
        bundle
            .profiles
            .insert("fresh".to_owned(), ProfileConfig::default());

        let report = store
            .import_bundle(&bundle, SettingsImportMode::Replace)
            .unwrap();
        assert!(!report.devices_updated);
        assert_eq!(report.profiles_imported, vec!["fresh"]);
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("could not clear read-only devices.toml")),
            "{:?}",
            report.warnings
        );
    }
}
