//! Error types for `klang-config`.

use std::path::PathBuf;

use thiserror::Error;

/// Result alias for configuration persistence operations.
pub type Result<T> = std::result::Result<T, ConfigError>;

/// Errors returned when reading, validating, or atomically writing Klang TOML files.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Filesystem I/O failure.
    #[error("config i/o error at {}: {source}", path.display())]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to parse TOML content.
    #[error("failed to parse TOML at {}: {source}", path.display())]
    Parse {
        /// Path that failed to parse.
        path: PathBuf,
        /// Underlying TOML deserialization error.
        #[source]
        source: toml::de::Error,
    },

    /// Failed to serialize config to TOML.
    #[error("failed to serialize TOML: {0}")]
    Serialize(#[from] toml::ser::Error),

    /// Invalid profile, effect, or preset name (e.g. empty or containing path separators).
    #[error("invalid {kind} name {name:?}: {reason}")]
    InvalidName {
        /// Category (`"profile"`, `"effect"`, or `"preset"`).
        kind: &'static str,
        /// Rejected name.
        name: String,
        /// Reason for rejection.
        reason: &'static str,
    },

    /// Semantic validation error inside a loaded config or profile.
    #[error("invalid config value: {0}")]
    Validation(String),

    /// Requested profile or preset file does not exist.
    #[error("{kind} {name:?} not found")]
    NotFound {
        /// Category (`"profile"` or `"preset"`).
        kind: &'static str,
        /// Missing item name.
        name: String,
    },

    /// Target config file or directory is read-only (e.g. Nix store symlink or `/etc/klang`).
    #[error("config path {} is read-only: {reason}", path.display())]
    ReadOnly {
        /// Path that could not be modified.
        path: PathBuf,
        /// Human-readable explanation.
        reason: &'static str,
    },
}
