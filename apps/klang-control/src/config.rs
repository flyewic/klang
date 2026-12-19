//! Declarative TOML configuration for `klang-control` (`control.toml`).

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use klang_protocol::ToggleAction;
use serde::{Deserialize, Serialize};

use crate::dispatch::ControlAction;

/// Top-level `control.toml` configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ControlConfig {
    /// OSC UDP listener settings.
    pub(crate) osc: OscConfig,
    /// Global hotkey bindings (`combo` -> action).
    #[serde(default)]
    pub(crate) hotkeys: Vec<HotkeyBinding>,
}

/// OSC listener configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct OscConfig {
    /// Enable OSC UDP listener.
    pub(crate) enabled: bool,
    /// UDP bind address (default `127.0.0.1:9000`).
    pub(crate) bind: String,
}

impl Default for OscConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: "127.0.0.1:9000".to_owned(),
        }
    }
}

/// Global hotkey binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct HotkeyBinding {
    /// Key combination string (e.g. `"Super+Shift+M"`).
    pub(crate) combo: String,
    /// Action to execute on `klangd`.
    pub(crate) action: ControlActionSpec,
}

/// Configured action mapped to a `klangd` RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ControlActionSpec {
    /// Set gain on `target` (using `max_db` when triggered as a hotkey).
    Gain {
        /// Target virtual ID or node ID.
        target: String,
        /// Minimum gain in dB (default `-60.0`).
        #[serde(default = "default_min_db")]
        min_db: f32,
        /// Maximum gain in dB (default `0.0`).
        #[serde(default)]
        max_db: f32,
    },
    /// Toggle mute on `target`.
    Mute {
        /// Target virtual ID or node ID.
        target: String,
    },
    /// Toggle solo on `target`.
    Solo {
        /// Target virtual ID.
        target: String,
    },
    /// Toggle mono sum on `target`.
    Mono {
        /// Target virtual ID.
        target: String,
    },
    /// Load a named profile.
    Profile {
        /// Profile name.
        name: String,
    },
    /// Undo the last transaction.
    Undo,
    /// Redo the last undone transaction.
    Redo,
}

impl ControlActionSpec {
    /// Resolves this declarative hotkey action into a [`ControlAction`] for `klangd`.
    pub(crate) fn to_action(&self) -> ControlAction {
        match self {
            Self::Gain {
                target,
                min_db,
                max_db,
            } => ControlAction::SetGain {
                target: target.clone(),
                gain_db: min_db.max(*max_db).clamp(-96.0, 18.0),
            },
            Self::Mute { target } => ControlAction::SetMute {
                target: target.clone(),
                action: ToggleAction::Toggle,
            },
            Self::Solo { target } => ControlAction::SetSolo {
                target: target.clone(),
                action: ToggleAction::Toggle,
            },
            Self::Mono { target } => ControlAction::SetMono {
                target: target.clone(),
                action: ToggleAction::Toggle,
            },
            Self::Profile { name } => ControlAction::LoadProfile { name: name.clone() },
            Self::Undo => ControlAction::Undo,
            Self::Redo => ControlAction::Redo,
        }
    }
}

const fn default_min_db() -> f32 {
    -60.0
}

/// Resolves the default `control.toml` path (`$XDG_CONFIG_HOME/klang/control.toml`).
pub(crate) fn default_control_config_path() -> PathBuf {
    klang_config::default_config_dir().join("control.toml")
}

/// Whether a missing config file is an error or falls back to defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigPresence {
    /// Fall back to [`ControlConfig::default`] if the file does not exist.
    Optional,
    /// Fail if the file does not exist (explicit `--config`).
    Required,
}

/// Largest `control.toml` accepted (defends against device/FIFO or oversized config files).
const MAX_CONTROL_CONFIG_BYTES: u64 = 1024 * 1024;

/// Loads `control.toml` from `path`.
pub(crate) fn load_config(path: &Path, presence: ConfigPresence) -> Result<ControlConfig> {
    let raw = match klang_config::read_bounded_string(path, MAX_CONTROL_CONFIG_BYTES) {
        Ok(raw) => raw,
        Err(klang_config::ConfigError::Io { source, .. })
            if source.kind() == io::ErrorKind::NotFound && presence == ConfigPresence::Optional =>
        {
            return Ok(ControlConfig::default());
        }
        Err(err) => {
            return Err(err).with_context(|| format!("reading control config {}", path.display()));
        }
    };
    let cfg: ControlConfig = toml::from_str(&raw)
        .with_context(|| format!("parsing control config {}", path.display()))?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_osc_and_hotkey_config() {
        let sample = r#"
[osc]
enabled = true
bind = "127.0.0.1:9100"

[[hotkeys]]
combo = "Super+Shift+M"
action = { type = "mute", target = "mic" }
"#;
        let cfg: ControlConfig = toml::from_str(sample).unwrap();
        assert_eq!(cfg.osc.bind, "127.0.0.1:9100");
        assert_eq!(cfg.hotkeys.len(), 1);
        assert_eq!(
            cfg.hotkeys[0].action.to_action(),
            ControlAction::SetMute {
                target: "mic".to_owned(),
                action: ToggleAction::Toggle,
            }
        );
    }

    #[test]
    fn load_config_honors_required_flag_for_missing_file() {
        let missing = Path::new("/nonexistent/klang-control-test-config.toml");
        assert!(load_config(missing, ConfigPresence::Optional).is_ok());
        assert!(load_config(missing, ConfigPresence::Required).is_err());
    }
}
