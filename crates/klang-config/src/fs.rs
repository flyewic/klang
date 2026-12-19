//! Atomic TOML file I/O, slug validation, and read-only target protection.

use std::fs;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;

use crate::error::{ConfigError, Result};

/// Maximum size of a Klang TOML config, profile, preset, or chain preset file (4 MiB).
pub(crate) const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum size of a `klang-gui` theme file (1 MiB).
pub(crate) const MAX_THEME_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum size of an EasyEffects preset or autoload JSON file (4 MiB).
pub(crate) const MAX_EASYEFFECTS_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum size of the daemon live-state hand-over file (1 MiB).
pub(crate) const MAX_RESUME_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum size of a plugin `plugin.toml` manifest (64 KiB).
pub(crate) const MAX_MANIFEST_FILE_BYTES: u64 = 64 * 1024;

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

pub(crate) fn is_readonly_io_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
    )
}

pub(crate) fn map_io_or_readonly(
    path: &Path,
    source: std::io::Error,
    readonly_reason: &'static str,
) -> ConfigError {
    if is_readonly_io_error(&source) {
        ConfigError::ReadOnly {
            path: path.to_path_buf(),
            reason: readonly_reason,
        }
    } else {
        ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Reads a UTF-8 file while bounding its size and requiring a regular file.
///
/// Symlinks are followed, so read-only Nix/Home-Manager store links work. The size check uses
/// both the metadata length (to reject large regular files without reading them) and a bounded
/// read of `max_bytes + 1` bytes so a file that grows or is not seekable cannot bypass the cap.
///
/// # Errors
/// Returns [`ConfigError::Io`] for filesystem/UTF-8 read failures and [`ConfigError::Validation`]
/// when the path is not a regular file or exceeds `max_bytes` bytes.
pub fn read_bounded_string(path: &Path, max_bytes: u64) -> Result<String> {
    #[cfg(target_os = "linux")]
    let file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NONBLOCK prevents opening a FIFO from blocking before fstat verifies it is a regular
        // file, and has no effect on reads from regular files.
        const O_NONBLOCK: i32 = 0o4000;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(path)
    };
    #[cfg(not(target_os = "linux"))]
    let file = fs::File::open(path);
    let file = file.map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let meta = file.metadata().map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Err(ConfigError::Validation(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(ConfigError::Validation(format!(
            "{} exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    let mut raw = String::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_string(&mut raw)
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(ConfigError::Validation(format!(
            "{} exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    Ok(raw)
}

pub(crate) fn read_toml_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let raw = match read_bounded_string(path, MAX_CONFIG_FILE_BYTES) {
        Ok(raw) => raw,
        Err(ConfigError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let parsed = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(Some(parsed))
}

/// Refuses to overwrite or unlink declaratively managed read-only symlinks (e.g. Nix store links).
pub(crate) fn ensure_writable_target(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                match fs::metadata(path) {
                    Ok(target_meta) if target_meta.permissions().readonly() => {
                        return Err(ConfigError::ReadOnly {
                            path: path.to_path_buf(),
                            reason: "managed symlink points to a read-only file (e.g. Nix store)",
                        });
                    }
                    Ok(_) => {}
                    Err(source) if source.kind() == ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(map_io_or_readonly(
                            path,
                            source,
                            "symlink target is not accessible for writing",
                        ));
                    }
                }
            } else if meta.permissions().readonly() {
                return Err(ConfigError::ReadOnly {
                    path: path.to_path_buf(),
                    reason: "target file is read-only",
                });
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(map_io_or_readonly(
            path,
            source,
            "config directory or parent path is not writable",
        )),
    }
}

/// A rendered TOML file written to a temporary file in its destination directory, ready to be
/// renamed into place by [`StagedToml::commit`].
pub(crate) struct StagedToml {
    path: PathBuf,
    temp: NamedTempFile,
}

impl StagedToml {
    /// Atomically replaces the destination path with the staged file.
    pub(crate) fn commit(self) -> Result<()> {
        self.temp
            .persist(&self.path)
            .map_err(|err| map_io_or_readonly(&self.path, err.error, "config path is read-only"))?;
        Ok(())
    }
}

/// Writes `rendered` to a synced temporary file beside `path` without touching `path` yet.
pub(crate) fn stage_raw(path: &Path, rendered: &str) -> Result<StagedToml> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|source| map_io_or_readonly(parent, source, "config directory is read-only"))?;
    let mut temp = NamedTempFile::new_in(parent)
        .map_err(|source| map_io_or_readonly(parent, source, "config directory is read-only"))?;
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
    Ok(StagedToml {
        path: path.to_path_buf(),
        temp,
    })
}

pub(crate) fn write_toml_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    ensure_writable_target(path)?;
    let rendered = toml::to_string_pretty(value)?;
    stage_raw(path, &rendered)?.commit()
}

pub(crate) fn list_toml_stems(dir: &Path) -> Result<Vec<String>> {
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
        if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_slug("file", stem).is_err() {
            continue;
        }
        // Follow symlinks so valid read-only Nix store links are listed, skipping dangling
        // links (NotFound) and non-regular entries while propagating other I/O errors.
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(source) => return Err(ConfigError::Io { path, source }),
        };
        if !meta.is_file() {
            continue;
        }
        names.push(stem.to_owned());
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_reader_enforces_limits_and_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ok.toml");
        fs::write(&file, "a = 1\n").unwrap();
        assert_eq!(read_bounded_string(&file, 64).unwrap(), "a = 1\n");

        let exact = dir.path().join("exact.toml");
        fs::write(&exact, "1234").unwrap();
        assert_eq!(read_bounded_string(&exact, 4).unwrap(), "1234");
        let oversize_err = read_bounded_string(&exact, 3).unwrap_err();
        assert!(
            matches!(oversize_err, ConfigError::Validation(_)),
            "{oversize_err}"
        );

        let file_err = dir.path().join("missing.toml");
        let missing_err = read_bounded_string(&file_err, 64).unwrap_err();
        assert!(
            matches!(missing_err, ConfigError::Io { source, .. } if source.kind() == ErrorKind::NotFound)
        );

        let directory_err = read_bounded_string(dir.path(), 64).unwrap_err();
        assert!(
            matches!(directory_err, ConfigError::Validation(_)),
            "{directory_err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn bounded_reader_follows_symlinks_for_read_only_targets() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("store.toml");
        fs::write(&target, "theme = \"dark\"\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            read_bounded_string(&link, 64).unwrap(),
            "theme = \"dark\"\n"
        );
    }

    #[test]
    fn read_toml_optional_missing_is_none_and_oversize_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        assert_eq!(read_toml_optional::<toml::Table>(&missing).unwrap(), None);

        let huge = dir.path().join("huge.toml");
        let body = "#".repeat(usize::try_from(MAX_CONFIG_FILE_BYTES).unwrap() + 1);
        fs::write(&huge, body).unwrap();
        let huge_err = read_toml_optional::<toml::Table>(&huge).unwrap_err();
        assert!(matches!(huge_err, ConfigError::Validation(_)), "{huge_err}");
    }

    #[test]
    fn list_toml_stems_skips_invalid_slugs_and_non_regular_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("valid.toml"), "a = 1\n").unwrap();
        fs::write(dir.path().join("Bad Name.toml"), "a = 1\n").unwrap();
        fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
        fs::create_dir(dir.path().join("directory.toml")).unwrap();

        assert_eq!(list_toml_stems(dir.path()).unwrap(), vec!["valid"]);
    }

    #[cfg(unix)]
    #[test]
    fn list_toml_stems_includes_regular_symlinks_and_skips_dangling_or_dir_links() {
        let dir = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let target = store.path().join("profiles.toml");
        fs::write(&target, "a = 1\n").unwrap();
        fs::create_dir(store.path().join("adir.toml")).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("linked.toml")).unwrap();
        std::os::unix::fs::symlink(
            store.path().join("adir.toml"),
            dir.path().join("dirlink.toml"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            store.path().join("missing.toml"),
            dir.path().join("dangling.toml"),
        )
        .unwrap();

        assert_eq!(list_toml_stems(dir.path()).unwrap(), vec!["linked"]);
    }
}

#[cfg(test)]
mod prop_tests {
    use std::path::{Component, Path};

    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Whatever a client sends, an accepted name stays one plain file name under the root.
        #[test]
        fn accepted_slugs_never_escape_the_root(name in "\\PC{0,40}") {
            if validate_slug("profile", &name).is_ok() {
                let root = Path::new("/klang/profiles");
                let path = root.join(format!("{name}.toml"));
                prop_assert_eq!(path.parent(), Some(root));
                prop_assert!(path.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_))));
            }
        }

        /// Traversal and separators are always refused.
        #[test]
        fn traversal_is_always_refused(prefix in "[a-z]{0,6}", suffix in "[a-z]{0,6}", bad in prop::sample::select(vec!["..", "/", "\\", "\0"])) {
            let name = format!("{prefix}{bad}{suffix}");
            prop_assert!(validate_slug("profile", &name).is_err());
        }
    }
}
