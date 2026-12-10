//! Atomic TOML file I/O, slug validation, and read-only target protection.

use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tempfile::NamedTempFile;

use crate::error::{ConfigError, Result};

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

pub(crate) fn read_toml_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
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

pub(crate) fn write_toml_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    ensure_writable_target(path)?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|source| map_io_or_readonly(parent, source, "config directory is read-only"))?;

    let rendered = toml::to_string_pretty(value)?;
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
    temp.persist(path)
        .map_err(|err| map_io_or_readonly(path, err.error, "config path is read-only"))?;
    Ok(())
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
        if path.extension().and_then(|ext| ext.to_str()) == Some("toml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            names.push(stem.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub(crate) fn list_subdirs(dir: &Path) -> Result<Vec<String>> {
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
        if path.is_dir()
            && let Some(name) = path.file_name().and_then(|s| s.to_str())
            && validate_slug("effect", name).is_ok()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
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
