//! Declarative TOML configuration for `klang-control` (`control.toml`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

/// Top-level `control.toml` configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ControlConfig {
    /// OSC UDP listener settings.
    pub(crate) osc: OscConfig,
    /// MIDI CC/Note bindings.
    #[serde(default)]
    pub(crate) midi: Vec<MidiBinding>,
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

/// One MIDI CC or Note binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct MidiBinding {
    /// MIDI channel (`0..=15`).
    #[serde(default)]
    pub(crate) channel: u8,
    /// Trigger kind (`cc` or `note`).
    #[serde(flatten)]
    pub(crate) trigger: MidiTrigger,
    /// Action to execute on `klangd`.
    pub(crate) action: ControlActionSpec,
}

/// MIDI message selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MidiTrigger {
    /// Control Change controller number (`0..=127`).
    Cc(u8),
    /// Note On key number (`0..=127`).
    Note(u8),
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
    /// Map a continuous `0.0..=1.0` control to `[min_db, max_db]` on `target`.
    Gain {
        /// Target virtual ID or node ID.
        target: String,
        /// Minimum gain in dB (default `-60.0`).
        #[serde(default = "default_min_db")]
        min_db: f32,
        /// Maximum gain in dB (default `0.0`).
        #[serde(default)]
        max_db: f32,
        /// Enable soft-takeover pickup so physical faders don't jump volume abruptly.
        #[serde(default = "default_true")]
        pickup: bool,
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

const fn default_min_db() -> f32 {
    -60.0
}

const fn default_true() -> bool {
    true
}

/// Resolves the default `control.toml` path (`$XDG_CONFIG_HOME/klang/control.toml`).
pub(crate) fn default_control_config_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            return p.join("klang").join("control.toml");
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".config")
            .join("klang")
            .join("control.toml");
    }
    PathBuf::from("control.toml")
}

impl ControlConfig {
    /// Validates MIDI channel (`0..=15`) and CC/Note (`0..=127`) ranges.
    pub(crate) fn validate(&self) -> Result<()> {
        for (idx, binding) in self.midi.iter().enumerate() {
            if binding.channel > 15 {
                bail!(
                    "midi[{idx}]: channel {} out of range (expected 0..=15)",
                    binding.channel
                );
            }
            match binding.trigger {
                MidiTrigger::Cc(cc) if cc > 127 => {
                    bail!("midi[{idx}]: cc {cc} out of range (expected 0..=127)");
                }
                MidiTrigger::Note(note) if note > 127 => {
                    bail!("midi[{idx}]: note {note} out of range (expected 0..=127)");
                }
                MidiTrigger::Cc(_) | MidiTrigger::Note(_) => {}
            }
        }
        Ok(())
    }
}

/// Whether a missing config file is an error or falls back to defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigPresence {
    /// Fall back to [`ControlConfig::default`] if the file does not exist.
    Optional,
    /// Fail if the file does not exist (explicit `--config`).
    Required,
}

/// Loads `control.toml` from `path`.
pub(crate) fn load_config(path: &Path, presence: ConfigPresence) -> Result<ControlConfig> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err)
            if err.kind() == io::ErrorKind::NotFound && presence == ConfigPresence::Optional =>
        {
            return Ok(ControlConfig::default());
        }
        Err(err) => {
            return Err(err).with_context(|| format!("reading control config {}", path.display()));
        }
    };
    let cfg: ControlConfig = toml::from_str(&raw)
        .with_context(|| format!("parsing control config {}", path.display()))?;
    cfg.validate()?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_midi_osc_and_hotkey_config() {
        let sample = r#"
[osc]
enabled = true
bind = "127.0.0.1:9100"

[[midi]]
channel = 0
cc = 7
action = { type = "gain", target = "music", min_db = -48.0, max_db = 0.0, pickup = true }

[[midi]]
channel = 0
note = 36
action = { type = "mute", target = "mic" }

[[hotkeys]]
combo = "Super+Shift+M"
action = { type = "mute", target = "mic" }
"#;
        let cfg: ControlConfig = toml::from_str(sample).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.osc.bind, "127.0.0.1:9100");
        assert_eq!(cfg.midi.len(), 2);
        assert_eq!(cfg.midi[0].trigger, MidiTrigger::Cc(7));
        assert_eq!(cfg.midi[1].trigger, MidiTrigger::Note(36));
        assert_eq!(cfg.hotkeys.len(), 1);
    }

    #[test]
    fn rejects_out_of_range_midi_bindings() {
        let bad_channel: ControlConfig = toml::from_str(
            r#"
[[midi]]
channel = 16
cc = 7
action = { type = "mute", target = "mic" }
"#,
        )
        .unwrap();
        assert!(bad_channel.validate().is_err());

        let bad_controller: ControlConfig = toml::from_str(
            r#"
[[midi]]
channel = 0
cc = 128
action = { type = "mute", target = "mic" }
"#,
        )
        .unwrap();
        assert!(bad_controller.validate().is_err());
    }

    #[test]
    fn load_config_honors_required_flag_for_missing_file() {
        let missing = Path::new("/nonexistent/klang-control-test-config.toml");
        assert!(load_config(missing, ConfigPresence::Optional).is_ok());
        assert!(load_config(missing, ConfigPresence::Required).is_err());
    }
}
