//! One-shot live state hand-over between a `klangd` that is restarting and its successor.
//!
//! `system.restart` writes a [`ResumeState`] next to the control socket in the private runtime
//! directory, and the next daemon process consumes it on startup with [`take_resume_state`]. The
//! file never outlives one hand-over: it is removed as soon as it is read, and a file older than
//! [`RESUME_MAX_AGE`] is ignored so a stale hand-over can't override the saved profile days later.

use std::fs;
use std::io::{ErrorKind, Read as _};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Result};
use crate::fs::write_toml_atomic;
use crate::model::ProfileConfig;

/// File name of the hand-over file inside the runtime directory.
pub const RESUME_FILE_NAME: &str = "resume.toml";

/// Current [`ResumeState`] format version.
pub const RESUME_STATE_VERSION: u32 = 1;

/// Oldest hand-over file a starting daemon still restores.
pub const RESUME_MAX_AGE: Duration = Duration::from_secs(120);

/// Largest hand-over file a starting daemon reads.
const MAX_RESUME_BYTES: u64 = 4 * 1024 * 1024;

/// Live engine state handed from a restarting daemon to the next process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeState {
    /// Format version (must equal [`RESUME_STATE_VERSION`]).
    pub version: u32,
    /// Version of the daemon that wrote the file.
    pub daemon_version: String,
    /// Unix timestamp (seconds) when the file was written.
    pub written_at: u64,
    /// Profile name that was active, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    /// Live topology, including edits that were never saved to the profile.
    pub profile: ProfileConfig,
}

impl ResumeState {
    /// Builds a hand-over stamped with the current time.
    pub fn new(
        daemon_version: impl Into<String>,
        active_profile: Option<String>,
        profile: ProfileConfig,
    ) -> Self {
        Self {
            version: RESUME_STATE_VERSION,
            daemon_version: daemon_version.into(),
            written_at: unix_now(),
            active_profile,
            profile,
        }
    }
}

/// Atomically writes `state` to `path` (mode `0600` via the temp file).
///
/// # Errors
/// Returns [`ConfigError`] if serialization or the atomic write fails.
pub fn save_resume_state(path: &Path, state: &ResumeState) -> Result<()> {
    write_toml_atomic(path, state)
}

/// Reads and removes the hand-over file at `path`.
///
/// Returns `Ok(None)` when there is no file or it is older than [`RESUME_MAX_AGE`]. The file is
/// removed whether or not it parses, so one bad hand-over never blocks later startups.
///
/// # Errors
/// Returns [`ConfigError`] if the file is not a regular file, is too large, can't be read, fails
/// to parse, has an unsupported version, or holds an invalid profile.
pub fn take_resume_state(path: &Path) -> Result<Option<ResumeState>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if !meta.file_type().is_file() {
        return Err(ConfigError::Validation(format!(
            "resume file {} is not a regular file",
            path.display()
        )));
    }

    let raw = read_bounded(path);
    if let Err(source) = fs::remove_file(path)
        && source.kind() != ErrorKind::NotFound
    {
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    let raw = raw?;

    let state: ResumeState = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    if state.version != RESUME_STATE_VERSION {
        return Err(ConfigError::Validation(format!(
            "unsupported resume file version {} (expected {RESUME_STATE_VERSION})",
            state.version
        )));
    }
    let age = unix_now().saturating_sub(state.written_at);
    if age > RESUME_MAX_AGE.as_secs() {
        return Ok(None);
    }
    state.profile.validate()?;
    Ok(Some(state))
}

fn read_bounded(path: &Path) -> Result<String> {
    let io_err = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = fs::File::open(path).map_err(io_err)?;
    let mut raw = String::new();
    file.take(MAX_RESUME_BYTES.saturating_add(1))
        .read_to_string(&mut raw)
        .map_err(io_err)?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_RESUME_BYTES {
        return Err(ConfigError::Validation(format!(
            "resume file {} exceeds {MAX_RESUME_BYTES} bytes",
            path.display()
        )));
    }
    Ok(raw)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::model::{VirtualNodeConfig, VirtualNodeKindConfig};

    fn sample_profile() -> ProfileConfig {
        ProfileConfig {
            virtual_nodes: vec![VirtualNodeConfig {
                id: "music".to_owned(),
                label: "Music".to_owned(),
                kind: VirtualNodeKindConfig::Sink,
                channels: 2,
                color: None,
                gain_db: -3.0,
                pan: 0.0,
                muted: false,
                solo: false,
                mono: false,
                sends: std::collections::BTreeMap::new(),
                dsp_chain: Vec::new(),
            }],
            ..ProfileConfig::default()
        }
    }

    #[test]
    fn roundtrips_once_then_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RESUME_FILE_NAME);
        let state = ResumeState::new("0.2.0", Some("gaming".to_owned()), sample_profile());
        save_resume_state(&path, &state).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "resume file must be private, got {mode:o}");

        assert_eq!(take_resume_state(&path).unwrap(), Some(state));
        assert!(!path.exists());
        assert_eq!(take_resume_state(&path).unwrap(), None);
    }

    #[test]
    fn stale_file_is_ignored_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RESUME_FILE_NAME);
        let mut state = ResumeState::new("0.2.0", None, sample_profile());
        state.written_at = unix_now().saturating_sub(RESUME_MAX_AGE.as_secs() + 5);
        save_resume_state(&path, &state).unwrap();

        assert_eq!(take_resume_state(&path).unwrap(), None);
        assert!(!path.exists());
    }

    #[test]
    fn malformed_file_errors_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RESUME_FILE_NAME);
        fs::write(&path, "version = 1\nnot toml at all [[[").unwrap();

        let err = take_resume_state(&path).unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }), "{err}");
        assert!(!path.exists());
    }

    #[test]
    fn unknown_fields_and_versions_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RESUME_FILE_NAME);
        let now = unix_now();
        fs::write(
            &path,
            format!("version = 1\ndaemon_version = \"0.2.0\"\nwritten_at = {now}\nsurprise = true\n[profile]\n"),
        )
        .unwrap();
        assert!(take_resume_state(&path).is_err());

        fs::write(
            &path,
            format!("version = 99\ndaemon_version = \"0.2.0\"\nwritten_at = {now}\n[profile]\n"),
        )
        .unwrap();
        let err = take_resume_state(&path).unwrap_err();
        assert!(matches!(err, ConfigError::Validation(_)), "{err}");
    }

    #[test]
    fn symlinks_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.toml");
        fs::write(&target, "").unwrap();
        let path = dir.path().join(RESUME_FILE_NAME);
        std::os::unix::fs::symlink(&target, &path).unwrap();

        assert!(take_resume_state(&path).is_err());
        assert!(
            target.exists(),
            "must not follow or remove the symlink target"
        );
    }

    #[test]
    fn oversized_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RESUME_FILE_NAME);
        let big = usize::try_from(MAX_RESUME_BYTES).unwrap() + 16;
        fs::write(&path, "#".repeat(big)).unwrap();

        let err = take_resume_state(&path).unwrap_err();
        assert!(matches!(err, ConfigError::Validation(_)), "{err}");
        assert!(!path.exists());
    }
}

#[cfg(test)]
mod prop_tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Whatever ends up in the runtime directory, reading it never panics.
        #[test]
        fn arbitrary_contents_never_panic(raw in "\\PC{0,400}") {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(RESUME_FILE_NAME);
            fs::write(&path, raw).unwrap();
            drop(take_resume_state(&path));
            prop_assert!(!path.exists());
        }
    }
}
