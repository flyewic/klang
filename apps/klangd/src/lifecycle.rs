//! Daemon build info, install source detection, and the `system.restart` hand-over.
//!
//! `klangd` never updates itself. Package managers (Nix, pacman/AUR, Flatpak) or the user replace
//! the binary, and this module notices that and restarts onto the new build on request:
//!
//! - Under systemd the daemon exits with [`RESTART_EXIT_CODE`] and the unit starts its current
//!   `ExecStart` again (`RestartForceExitStatus=75`), which picks up a new Nix store path.
//! - Without a supervisor it re-executes the on-disk binary in place with the same arguments.
//!
//! Either way the live state goes through `resume.toml` in the private runtime directory (see
//! [`klang_config::take_resume_state`]).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use klang_protocol::{DaemonInfo, InstallSource, PROTOCOL_VERSION, RestartMode, Supervisor};
use tokio::sync::watch;

/// Exit code asking systemd to start the unit again (`RestartForceExitStatus=75`, `EX_TEMPFAIL`).
pub(crate) const RESTART_EXIT_CODE: u8 = 75;

const PROC_SELF_EXE: &str = "/proc/self/exe";
const DELETED_SUFFIX: &str = " (deleted)";

/// Whether this process restored a restart hand-over on startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Startup {
    /// Normal startup from the saved profile.
    Fresh,
    /// Live state restored from a previous daemon's `system.restart`.
    Resumed,
}

/// Shared daemon lifecycle state (cheap to clone).
#[derive(Debug, Clone)]
pub(crate) struct Lifecycle {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    started: Instant,
    resumed: bool,
    supervisor: Supervisor,
    resume_path: OnceLock<PathBuf>,
    restart_tx: watch::Sender<Option<RestartMode>>,
}

impl Lifecycle {
    /// Creates lifecycle state for a daemon that started as described by `startup`.
    pub(crate) fn new(startup: Startup) -> Self {
        let supervisor = supervisor_from_env(std::env::var_os("INVOCATION_ID"));
        Self::with_supervisor(startup, supervisor)
    }

    pub(crate) fn with_supervisor(startup: Startup, supervisor: Supervisor) -> Self {
        let (restart_tx, _) = watch::channel(None);
        Self {
            inner: Arc::new(Inner {
                started: Instant::now(),
                resumed: matches!(startup, Startup::Resumed),
                supervisor,
                resume_path: OnceLock::new(),
                restart_tx,
            }),
        }
    }

    /// Records where `system.restart` writes the hand-over (next to `control.sock`).
    pub(crate) fn set_resume_path(&self, path: PathBuf) {
        if self.inner.resume_path.set(path).is_err() {
            // Already set by an earlier bind; keep the first path.
        }
    }

    pub(crate) fn resume_path(&self) -> Option<&Path> {
        self.inner.resume_path.get().map(PathBuf::as_path)
    }

    /// How a restart would bring the daemon back.
    pub(crate) fn restart_mode(&self) -> RestartMode {
        match self.inner.supervisor {
            Supervisor::Systemd => RestartMode::Systemd,
            Supervisor::None => RestartMode::Exec,
        }
    }

    /// Marks a restart as requested and wakes [`Self::subscribe_restart`] listeners.
    pub(crate) fn request_restart(&self) -> RestartMode {
        let mode = self.restart_mode();
        self.inner.restart_tx.send_replace(Some(mode));
        mode
    }

    pub(crate) fn requested_restart(&self) -> Option<RestartMode> {
        *self.inner.restart_tx.borrow()
    }

    pub(crate) fn subscribe_restart(&self) -> watch::Receiver<Option<RestartMode>> {
        self.inner.restart_tx.subscribe()
    }

    /// Builds the `system.info` result from the running process.
    pub(crate) fn daemon_info(&self) -> DaemonInfo {
        let executable = running_executable();
        let flatpak_id = std::env::var_os("FLATPAK_ID");
        DaemonInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: PROTOCOL_VERSION.to_owned(),
            pid: std::process::id(),
            uptime_secs: self.inner.started.elapsed().as_secs(),
            executable: executable
                .as_ref()
                .map(|exe| exe.path.display().to_string()),
            install_source: detect_install_source(
                executable.as_ref().map(|exe| exe.path.as_path()),
                flatpak_id.as_deref(),
            ),
            supervisor: self.inner.supervisor,
            binary_replaced: executable.as_ref().is_some_and(binary_replaced),
            resumed: self.inner.resumed,
        }
    }
}

/// Path of the running binary plus whether the kernel reports it deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunningExe {
    path: PathBuf,
    deleted: bool,
}

fn running_executable() -> Option<RunningExe> {
    fs::read_link(PROC_SELF_EXE).ok().map(parse_exe_link)
}

/// Splits the `/proc/self/exe` link target into the on-disk path and the ` (deleted)` marker.
fn parse_exe_link(link: PathBuf) -> RunningExe {
    let raw = link.into_os_string();
    if let Some(stripped) = raw.as_bytes().strip_suffix(DELETED_SUFFIX.as_bytes()) {
        return RunningExe {
            path: PathBuf::from(OsString::from_vec(stripped.to_vec())),
            deleted: true,
        };
    }
    RunningExe {
        path: PathBuf::from(raw),
        deleted: false,
    }
}

/// `true` when the file at the executable path is no longer the inode this process runs.
fn binary_replaced(exe: &RunningExe) -> bool {
    if exe.deleted {
        return true;
    }
    let Ok(running) = fs::metadata(PROC_SELF_EXE) else {
        return false;
    };
    match fs::metadata(&exe.path) {
        Ok(on_disk) => (running.dev(), running.ino()) != (on_disk.dev(), on_disk.ino()),
        Err(_) => true,
    }
}

/// The on-disk binary to re-execute for an in-place restart.
pub(crate) fn exec_target() -> Option<PathBuf> {
    running_executable()
        .map(|exe| exe.path)
        .filter(|path| path.is_file())
}

/// Process arguments to hand to the re-executed daemon (everything after `argv[0]`).
pub(crate) fn exec_args() -> Vec<OsString> {
    std::env::args_os().skip(1).collect()
}

fn supervisor_from_env(invocation_id: Option<OsString>) -> Supervisor {
    if invocation_id.is_some_and(|id| !id.is_empty()) {
        Supervisor::Systemd
    } else {
        Supervisor::None
    }
}

/// Guesses how the binary at `exe` was installed.
fn detect_install_source(exe: Option<&Path>, flatpak_id: Option<&OsStr>) -> InstallSource {
    if flatpak_id.is_some_and(|id| !id.is_empty()) {
        return InstallSource::Flatpak;
    }
    let Some(exe) = exe else {
        return InstallSource::Unknown;
    };
    if exe.starts_with("/nix/store") {
        return InstallSource::Nix;
    }
    if exe.starts_with("/app") {
        return InstallSource::Flatpak;
    }
    if is_cargo_target(exe) {
        return InstallSource::Development;
    }
    if (exe.starts_with("/usr") && !exe.starts_with("/usr/local")) || exe.starts_with("/opt") {
        return InstallSource::SystemPackage;
    }
    InstallSource::Manual
}

/// Matches `.../target/{debug,release}/...` and `.../target/<triple>/{debug,release}/...`.
fn is_cargo_target(exe: &Path) -> bool {
    let parts: Vec<&OsStr> = exe.iter().collect();
    parts.windows(2).enumerate().any(|(idx, pair)| {
        let [first, second] = pair else {
            return false;
        };
        if *first != "target" {
            return false;
        }
        let is_profile = |part: &OsStr| part == "debug" || part == "release";
        is_profile(second) || parts.get(idx + 2).is_some_and(|third| is_profile(third))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_source_follows_the_executable_path() {
        let cases = [
            ("/nix/store/abc-klang-0.2.0/bin/klangd", InstallSource::Nix),
            ("/usr/bin/klangd", InstallSource::SystemPackage),
            ("/opt/klang/bin/klangd", InstallSource::SystemPackage),
            ("/usr/local/bin/klangd", InstallSource::Manual),
            ("/home/me/.local/bin/klangd", InstallSource::Manual),
            ("/app/bin/klangd", InstallSource::Flatpak),
            (
                "/home/me/klang/target/debug/klangd",
                InstallSource::Development,
            ),
            (
                "/home/me/klang/target/x86_64-unknown-linux-gnu/release/klangd",
                InstallSource::Development,
            ),
            ("/home/me/target/klangd", InstallSource::Manual),
        ];
        for (path, expected) in cases {
            assert_eq!(
                detect_install_source(Some(Path::new(path)), None),
                expected,
                "{path}"
            );
        }
        assert_eq!(detect_install_source(None, None), InstallSource::Unknown);
        assert_eq!(
            detect_install_source(
                Some(Path::new("/usr/bin/klangd")),
                Some(OsStr::new("dev.klang.Klang"))
            ),
            InstallSource::Flatpak
        );
    }

    #[test]
    fn deleted_marker_is_stripped_from_the_exe_link() {
        assert_eq!(
            parse_exe_link(PathBuf::from("/usr/bin/klangd (deleted)")),
            RunningExe {
                path: PathBuf::from("/usr/bin/klangd"),
                deleted: true
            }
        );
        assert_eq!(
            parse_exe_link(PathBuf::from("/usr/bin/klangd")),
            RunningExe {
                path: PathBuf::from("/usr/bin/klangd"),
                deleted: false
            }
        );
    }

    #[test]
    fn replaced_binary_is_detected_by_inode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("klangd");
        // The test binary is the "running" inode; any other file at the path counts as replaced.
        fs::write(&path, b"new build").unwrap();
        assert!(binary_replaced(&RunningExe {
            path: path.clone(),
            deleted: false
        }));
        assert!(binary_replaced(&RunningExe {
            path: dir.path().join("missing"),
            deleted: false
        }));
        assert!(binary_replaced(&RunningExe {
            path,
            deleted: true
        }));

        let running = running_executable().unwrap();
        assert!(!running.deleted);
        assert!(!binary_replaced(&running));
    }

    #[test]
    fn supervisor_comes_from_invocation_id() {
        assert_eq!(
            supervisor_from_env(Some(OsString::from("0123abcd"))),
            Supervisor::Systemd
        );
        assert_eq!(supervisor_from_env(Some(OsString::new())), Supervisor::None);
        assert_eq!(supervisor_from_env(None), Supervisor::None);
    }

    #[test]
    fn restart_request_wakes_subscribers_once() {
        let lifecycle = Lifecycle::with_supervisor(Startup::Fresh, Supervisor::Systemd);
        let mut rx = lifecycle.subscribe_restart();
        assert_eq!(lifecycle.requested_restart(), None);
        assert_eq!(lifecycle.request_restart(), RestartMode::Systemd);
        assert!(rx.has_changed().unwrap());
        assert_eq!(*rx.borrow_and_update(), Some(RestartMode::Systemd));

        let exec = Lifecycle::with_supervisor(Startup::Resumed, Supervisor::None);
        assert_eq!(exec.restart_mode(), RestartMode::Exec);
        assert!(exec.daemon_info().resumed);
    }
}
