//! Manifest parsing and discovery for Tier 1 out-of-process integration plugins (`plugin.toml`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};
use crate::fs::{MAX_MANIFEST_FILE_BYTES, read_bounded_string};

/// Supported Klang integration plugin manifest API version.
pub const PLUGIN_API_VERSION: &str = "1";

/// Top-level `plugin.toml` manifest schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Plugin identity metadata.
    pub plugin: PluginMeta,
    /// Process runtime and supervision configuration.
    pub runtime: PluginRuntimeConfig,
    /// Optional plugin configuration schema metadata.
    #[serde(default)]
    pub config: PluginConfigMeta,
}

/// `[plugin]` table in `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMeta {
    /// Lowercase slug identifier matching the plugin directory name.
    pub id: String,
    /// Human-readable plugin name.
    pub name: String,
    /// Semantic version string.
    pub version: String,
    /// Short description.
    #[serde(default)]
    pub description: String,
    /// Klang plugin API version (must be `"1"`).
    pub api_version: String,
}

/// Restart policy in `[runtime]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginRestartConfig {
    /// Never restart after exit.
    Never,
    /// Restart on non-zero exit with exponential backoff.
    #[default]
    OnFailure,
    /// Always restart unless disabled.
    Always,
}

/// `[runtime]` table in `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRuntimeConfig {
    /// Executable and arguments (`command[0]` is resolved relative to the plugin directory if relative).
    pub command: Vec<String>,
    /// Restart policy (default `on-failure`).
    #[serde(default)]
    pub restart: PluginRestartConfig,
    /// Maximum consecutive restart attempts before marking the plugin failed (default `5`).
    #[serde(default = "default_max_restarts")]
    pub max_restarts: u32,
}

const fn default_max_restarts() -> u32 {
    5
}

/// `[config]` table in `plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginConfigMeta {
    /// Optional relative path to a JSON Schema file for the plugin's user config.
    #[serde(default)]
    pub schema: Option<String>,
}

/// Validated plugin manifest paired with its installation directory on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPlugin {
    /// Parsed and validated manifest.
    pub manifest: PluginManifest,
    /// Installation root directory containing `plugin.toml`.
    pub dir: PathBuf,
    /// Resolved executable path for `manifest.runtime.command[0]`.
    pub executable: PathBuf,
}

impl PluginManifest {
    /// Parses and validates a `plugin.toml` manifest string.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if required fields or security invariants fail.
    pub fn parse_and_validate(raw: &str, plugin_dir: &Path) -> Result<DiscoveredPlugin> {
        let manifest: Self = toml::from_str(raw).map_err(|source| ConfigError::Parse {
            path: plugin_dir.join("plugin.toml"),
            source,
        })?;
        validate_slug(&manifest.plugin.id)?;
        if let Some(dir_name) = plugin_dir.file_name().and_then(|n| n.to_str())
            && dir_name != manifest.plugin.id
        {
            return Err(ConfigError::Validation(format!(
                "plugin.id {:?} must match directory name {dir_name:?}",
                manifest.plugin.id
            )));
        }
        if manifest.plugin.name.trim().is_empty() {
            return Err(ConfigError::Validation(
                "plugin.name must not be empty".to_owned(),
            ));
        }
        if manifest.plugin.api_version != PLUGIN_API_VERSION {
            return Err(ConfigError::Validation(format!(
                "unsupported plugin api_version {:?} (expected {:?})",
                manifest.plugin.api_version, PLUGIN_API_VERSION
            )));
        }
        let Some(raw_cmd) = manifest.runtime.command.first() else {
            return Err(ConfigError::Validation(
                "runtime.command must not be empty".to_owned(),
            ));
        };
        if raw_cmd.trim().is_empty() {
            return Err(ConfigError::Validation(
                "runtime.command[0] must not be empty".to_owned(),
            ));
        }

        let cmd_path = Path::new(raw_cmd);
        let executable = if cmd_path.is_absolute() {
            cmd_path.to_path_buf()
        } else {
            // Prevent path traversal or symlink escapes out of the plugin directory.
            if cmd_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(ConfigError::Validation(format!(
                    "runtime.command[0] {raw_cmd:?} must not escape plugin directory"
                )));
            }
            let joined = plugin_dir.join(cmd_path);
            let canon_dir = fs::canonicalize(plugin_dir).map_err(|err| {
                ConfigError::Validation(format!(
                    "failed to canonicalize plugin directory {}: {err}",
                    plugin_dir.display()
                ))
            })?;
            let canon_exe = fs::canonicalize(&joined).map_err(|err| {
                ConfigError::Validation(format!(
                    "runtime.command[0] {raw_cmd:?} does not resolve inside plugin directory: {err}"
                ))
            })?;
            if !canon_exe.starts_with(&canon_dir) {
                return Err(ConfigError::Validation(format!(
                    "runtime.command[0] {raw_cmd:?} resolves outside plugin directory"
                )));
            }
            canon_exe
        };

        Ok(DiscoveredPlugin {
            manifest,
            dir: plugin_dir.to_path_buf(),
            executable,
        })
    }
}

fn validate_slug(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(ConfigError::Validation(format!(
            "plugin id {id:?} must be 1..=64 characters"
        )));
    }
    let valid = id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !valid || id.starts_with('-') || id.starts_with('_') {
        return Err(ConfigError::Validation(format!(
            "plugin id {id:?} must be a lowercase ASCII slug"
        )));
    }
    Ok(())
}

/// Returns the default plugin search directories in priority order:
/// 1. `$XDG_DATA_HOME/klang/plugins` (or `~/.local/share/klang/plugins`)
/// 2. `/usr/share/klang/plugins`
pub fn default_plugin_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let xdg_dir = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("klang").join("plugins"));
    if let Some(dir) = xdg_dir {
        dirs.push(dir);
    } else if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        dirs.push(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("klang")
                .join("plugins"),
        );
    }
    dirs.push(PathBuf::from("/usr/share/klang/plugins"));
    dirs
}

fn read_bounded_manifest(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    read_bounded_string(path, MAX_MANIFEST_FILE_BYTES).ok()
}

/// Scans `search_dirs` (highest priority first) for `<dir>/<id>/plugin.toml` manifests.
pub fn discover_plugins(search_dirs: &[PathBuf]) -> Vec<DiscoveredPlugin> {
    let mut found: BTreeMap<String, DiscoveredPlugin> = BTreeMap::new();
    for root in search_dirs {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| !p.is_symlink() && p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let manifest_path = dir.join("plugin.toml");
            let Some(raw) = read_bounded_manifest(&manifest_path) else {
                continue;
            };
            if let Ok(plugin) = PluginManifest::parse_and_validate(&raw, &dir) {
                found
                    .entry(plugin.manifest.plugin.id.clone())
                    .or_insert(plugin);
            }
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_plugin_manifest_and_blocks_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("obs-bridge");
        fs::create_dir(&plugin_dir).unwrap();
        let exe_path = plugin_dir.join("obs-bridge");
        fs::write(&exe_path, b"#!/bin/sh\n").unwrap();
        let valid = r#"
[plugin]
id = "obs-bridge"
name = "OBS Bridge"
version = "0.1.0"
description = "Syncs mute state with OBS"
api_version = "1"

[runtime]
command = ["./obs-bridge", "--verbose"]
restart = "on-failure"
max_restarts = 3
"#;
        let parsed = PluginManifest::parse_and_validate(valid, &plugin_dir).unwrap();
        assert_eq!(parsed.manifest.plugin.id, "obs-bridge");
        assert_eq!(parsed.executable, fs::canonicalize(&exe_path).unwrap());

        let missing_exe = valid.replace("./obs-bridge", "./does-not-exist");
        assert!(PluginManifest::parse_and_validate(&missing_exe, &plugin_dir).is_err());

        let bad_escape = valid.replace("./obs-bridge", "../outside");
        assert!(PluginManifest::parse_and_validate(&bad_escape, &plugin_dir).is_err());

        let bad_api = valid.replace("api_version = \"1\"", "api_version = \"2\"");
        assert!(PluginManifest::parse_and_validate(&bad_api, &plugin_dir).is_err());

        let wrong_dir = dir.path().join("other-name");
        fs::create_dir(&wrong_dir).unwrap();
        assert!(PluginManifest::parse_and_validate(valid, &wrong_dir).is_err());
    }

    #[test]
    fn discovery_skips_oversized_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("huge");
        fs::create_dir(&plugin_dir).unwrap();
        let body = "x".repeat(usize::try_from(MAX_MANIFEST_FILE_BYTES).unwrap() + 1);
        fs::write(plugin_dir.join("plugin.toml"), body).unwrap();
        assert_eq!(discover_plugins(&[dir.path().to_path_buf()]).len(), 0);
    }
}
