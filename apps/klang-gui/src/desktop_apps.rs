//! Scans standard XDG `.desktop` directories for installed GUI applications so users can
//! create channel routing rules even when an app is not currently playing audio.

use std::collections::HashSet;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use klang_ui::InstalledApp;

const MAX_DESKTOP_FILE_BYTES: u64 = 64 * 1024;
const MAX_SCANNED_FILES: usize = 4096;

/// Discovers installed desktop applications from standard XDG application directories.
pub(crate) fn discover_installed_apps() -> Vec<InstalledApp> {
    discover_installed_apps_in(&default_application_dirs())
}

/// Standard XDG `.desktop` directories in user-first precedence order.
pub(crate) fn default_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        });
    if let Some(data_home) = data_home {
        dirs.push(data_home.join("applications"));
        dirs.push(data_home.join("flatpak/exports/share/applications"));
    }

    if let Some(raw) = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        for base in std::env::split_paths(&raw) {
            if base.is_absolute() {
                dirs.push(base.join("applications"));
            }
        }
    } else {
        dirs.push(PathBuf::from("/usr/local/share/applications"));
        dirs.push(PathBuf::from("/usr/share/applications"));
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    dirs
}

/// Scans `dirs` in order, keeping the first entry per lowercase binary name, sorted by display
/// name. Unreadable or malformed `.desktop` files are skipped silently.
pub(crate) fn discover_installed_apps_in(dirs: &[PathBuf]) -> Vec<InstalledApp> {
    let mut seen_bins: HashSet<String> = HashSet::new();
    let mut apps = Vec::new();
    let mut scanned = 0;

    'dirs: for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "desktop"))
            .collect();
        paths.sort();

        for path in paths {
            if scanned >= MAX_SCANNED_FILES {
                break 'dirs;
            }
            scanned += 1;
            let Some(raw) = read_bounded(&path) else {
                continue;
            };
            let Some(app) = parse_desktop_entry(&raw) else {
                continue;
            };
            let key = app.binary.to_ascii_lowercase();
            if seen_bins.insert(key) {
                apps.push(app);
            }
        }
    }

    apps.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.binary.cmp(&b.binary))
    });
    apps
}

fn read_bounded(path: &Path) -> Option<String> {
    // Follow symlinks (NixOS/Home-Manager), but refuse FIFOs/sockets/directories so opening
    // never blocks the GUI thread.
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut raw = String::new();
    file.take(MAX_DESKTOP_FILE_BYTES.saturating_add(1))
        .read_to_string(&mut raw)
        .ok()?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_DESKTOP_FILE_BYTES {
        return None;
    }
    Some(raw)
}

/// Parses the `[Desktop Entry]` section of a `.desktop` file into an [`InstalledApp`].
pub(crate) fn parse_desktop_entry(raw: &str) -> Option<InstalledApp> {
    let mut in_entry = false;
    let mut entry_type: Option<&str> = None;
    let mut name: Option<&str> = None;
    let mut exec: Option<&str> = None;
    let mut hidden = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val),
            "Name" => name = Some(val),
            "Exec" => exec = Some(val),
            "NoDisplay" | "Hidden" if val.eq_ignore_ascii_case("true") => hidden = true,
            _ => {}
        }
    }

    if hidden || entry_type != Some("Application") {
        return None;
    }
    let name = name?.trim();
    if name.is_empty() {
        return None;
    }
    let binary = extract_exec_binary(exec?)?;
    Some(InstalledApp {
        name: name.to_owned(),
        binary,
    })
}

/// Extracts the executable basename from a `.desktop` `Exec=` line, unwrapping `env`, `VAR=val`
/// assignments, and `flatpak run`.
pub(crate) fn extract_exec_binary(exec: &str) -> Option<String> {
    let tokens = split_exec_tokens(exec);
    let mut idx = 0;

    // Skip `env` wrapper and `KEY=VALUE` assignments.
    while let Some(tok) = tokens.get(idx) {
        let base = basename(tok);
        if base == "env" || (tok.contains('=') && !tok.starts_with('/')) {
            idx += 1;
            continue;
        }
        if idx > 0 && tok.starts_with('-') && tokens.first().is_some_and(|t| basename(t) == "env") {
            idx += 1;
            continue;
        }
        break;
    }

    let first = tokens.get(idx)?;
    let base = basename(first);
    // Flatpak desktop entries look like: `flatpak run --branch=stable ... com.discordapp.Discord`
    if base == "flatpak" {
        return tokens.get(idx + 1..).and_then(extract_flatpak_app);
    }
    clean_binary_name(base)
}

fn extract_flatpak_app(rest: &[String]) -> Option<String> {
    let mut seen_run = false;
    let mut command_bin: Option<String> = None;
    let mut app_id_fallback: Option<String> = None;
    let mut iter = rest.iter();

    while let Some(tok) = iter.next() {
        if !seen_run {
            if tok == "run" {
                seen_run = true;
            }
            continue;
        }
        if let Some(cmd) = tok.strip_prefix("--command=") {
            command_bin = clean_binary_name(basename(cmd));
            continue;
        }
        if tok == "--command" {
            if let Some(cmd) = iter.next() {
                command_bin = clean_binary_name(basename(cmd));
            }
            continue;
        }
        if tok.starts_with('-') || tok.starts_with('%') {
            continue;
        }
        if app_id_fallback.is_none() {
            let last = tok.rsplit('.').next().unwrap_or(tok);
            app_id_fallback = clean_binary_name(last);
        }
    }
    command_bin.or(app_id_fallback)
}

fn clean_binary_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('%') || trimmed.starts_with('-') {
        return None;
    }
    Some(trimmed.to_owned())
}

fn basename(token: &str) -> &str {
    Path::new(token)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(token)
}

fn split_exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in exec.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_wrapped_exec_lines() {
        assert_eq!(
            extract_exec_binary("/usr/bin/firefox %u").as_deref(),
            Some("firefox")
        );
        assert_eq!(
            extract_exec_binary("env PULSE_LATENCY_MSEC=30 /usr/bin/discord --start-minimized")
                .as_deref(),
            Some("discord")
        );
        assert_eq!(
            extract_exec_binary(
                "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=spotify com.spotify.Client %U"
            )
            .as_deref(),
            Some("spotify")
        );
        assert_eq!(
            extract_exec_binary(
                "/usr/bin/flatpak run --branch=stable --arch=x86_64 com.discordapp.Discord %U"
            )
            .as_deref(),
            Some("Discord")
        );
        assert_eq!(
            extract_exec_binary("\"/opt/My App/my-app\" %f").as_deref(),
            Some("my-app")
        );
    }

    #[test]
    fn skips_hidden_and_non_application_entries() {
        let hidden = "[Desktop Entry]\nType=Application\nName=Helper\nExec=/usr/bin/helper\nNoDisplay=true\n";
        assert_eq!(parse_desktop_entry(hidden), None);

        let link = "[Desktop Entry]\nType=Link\nName=Docs\nURL=https://example.com\n";
        assert_eq!(parse_desktop_entry(link), None);

        let valid = "[Desktop Entry]\nType=Application\nName=OBS Studio\nExec=obs %U\n\n[Desktop Action New]\nName=Other\nExec=wrong\n";
        assert_eq!(
            parse_desktop_entry(valid),
            Some(InstalledApp {
                name: "OBS Studio".to_owned(),
                binary: "obs".to_owned(),
            })
        );
    }

    #[test]
    fn discovers_deduplicates_and_sorts_across_dirs() {
        let user = tempfile::tempdir().unwrap();
        let sys = tempfile::tempdir().unwrap();
        fs::write(
            user.path().join("discord.desktop"),
            "[Desktop Entry]\nType=Application\nName=Discord (User)\nExec=/usr/bin/discord\n",
        )
        .unwrap();
        fs::write(
            sys.path().join("discord.desktop"),
            "[Desktop Entry]\nType=Application\nName=Discord\nExec=/usr/bin/discord\n",
        )
        .unwrap();
        fs::write(
            sys.path().join("alsa.desktop"),
            "[Desktop Entry]\nType=Application\nName=Audacity\nExec=audacity %F\n",
        )
        .unwrap();

        let found =
            discover_installed_apps_in(&[user.path().to_path_buf(), sys.path().to_path_buf()]);
        assert_eq!(
            found,
            vec![
                InstalledApp {
                    name: "Audacity".to_owned(),
                    binary: "audacity".to_owned(),
                },
                InstalledApp {
                    name: "Discord (User)".to_owned(),
                    binary: "discord".to_owned(),
                },
            ]
        );
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_desktop_files_never_panic(raw in "\\PC{0,300}") {
            let parsed = parse_desktop_entry(&raw);
            proptest::prop_assert!(parsed.as_ref().is_none_or(|a| !a.name.is_empty() && !a.binary.is_empty()));
        }
    }
}
