//! Engine (`klangd`) build info, update detection, and the restart flow behind the restart
//! banner and Settings → Engine.

use klang_protocol::{
    AudioStatus, DaemonInfo, InstallSource, ProcessKind, ProcessMetrics, Supervisor, SystemMetrics,
    UpdateState, parse_version,
};

use crate::state::{Fetch, UiState};

/// Where Klang's release downloads live, opened for manual installs.
pub const RELEASES_URL: &str = "https://github.com/flyewic/klang/releases";

/// Why the GUI asks for a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartNotice {
    /// A newer Klang is installed than the engine is running: restart the engine.
    EngineOutdated {
        /// Version this GUI was built as (what is installed now).
        installed: String,
        /// Version the running engine reports.
        running: String,
    },
    /// The engine's executable was replaced on disk since it started: restart the engine.
    BinaryReplaced {
        /// Version the running engine reports.
        running: String,
    },
    /// The engine is newer than this window: restart Klang itself.
    GuiOutdated {
        /// Version this GUI was built as.
        gui: String,
        /// Version the running engine reports.
        engine: String,
    },
}

impl RestartNotice {
    /// Whether restarting the engine resolves the notice (`false` means the GUI is stale).
    pub const fn engine_restart(&self) -> bool {
        !matches!(self, Self::GuiOutdated { .. })
    }

    /// One-line explanation shown in the banner and the Engine card.
    pub fn message(&self) -> String {
        match self {
            Self::EngineOutdated { installed, running } => {
                format!("Klang {installed} is installed, the engine is running {running}.")
            }
            Self::BinaryReplaced { running } => {
                format!("A new Klang engine is installed, the running engine is {running}.")
            }
            Self::GuiOutdated { gui, engine } => format!(
                "The engine is running Klang {engine}, this window is {gui}. Restart Klang to \
                 finish updating."
            ),
        }
    }
}

/// Decides whether `info` calls for a restart, given this GUI's own version.
///
/// Wraps [`DaemonInfo::update_state`] (shared with the CLI) and picks the wording: name the
/// installed version when this GUI is newer than the engine, else just say the binary changed.
pub fn restart_notice(gui_version: &str, info: &DaemonInfo) -> Option<RestartNotice> {
    match info.update_state(gui_version) {
        UpdateState::Current => None,
        UpdateState::EngineOutdated => {
            let gui_newer = matches!(
                (parse_version(gui_version), parse_version(&info.version)),
                (Some(gui), Some(engine)) if gui > engine
            );
            Some(if gui_newer {
                RestartNotice::EngineOutdated {
                    installed: gui_version.to_owned(),
                    running: info.version.clone(),
                }
            } else {
                RestartNotice::BinaryReplaced {
                    running: info.version.clone(),
                }
            })
        }
        UpdateState::ClientOutdated => Some(RestartNotice::GuiOutdated {
            gui: gui_version.to_owned(),
            engine: info.version.clone(),
        }),
    }
}

/// Where a restart stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RestartPhase {
    /// No restart in progress.
    #[default]
    Idle,
    /// Asked for (or announced by `klangd`); the connection has not dropped yet.
    Requested {
        /// Engine version before the restart, to tell "restarted" from "updated".
        from: Option<String>,
    },
    /// The connection dropped; waiting for the engine to come back.
    Down {
        /// Engine version before the restart.
        from: Option<String>,
    },
}

/// Engine details and restart state for the banner and Settings → Engine.
#[derive(Debug, Clone)]
pub struct EngineState {
    /// `system.info` answer: `Failed` when the daemon is too old to answer it.
    pub info: Fetch<DaemonInfo>,
    /// Latest `system.metrics` answer, refreshed only while Settings is open.
    pub metrics: Fetch<SystemMetrics>,
    /// Version of this GUI build (overridable for tests and scenes).
    pub gui_version: String,
    /// Restart progress.
    pub restart: RestartPhase,
    /// Notice the user closed in the banner; a different notice shows again.
    pub dismissed: Option<RestartNotice>,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            info: Fetch::Idle,
            metrics: Fetch::Idle,
            gui_version: env!("CARGO_PKG_VERSION").to_owned(),
            restart: RestartPhase::Idle,
            dismissed: None,
        }
    }
}

impl EngineState {
    /// Whether a restart is in flight.
    pub const fn restarting(&self) -> bool {
        !matches!(self.restart, RestartPhase::Idle)
    }

    /// The current restart notice, if any.
    pub fn notice(&self) -> Option<RestartNotice> {
        restart_notice(&self.gui_version, self.info.ready()?)
    }

    /// The notice the banner shows: not while restarting, and not once dismissed.
    pub fn banner(&self) -> Option<RestartNotice> {
        if self.restarting() {
            return None;
        }
        self.notice().filter(|n| self.dismissed.as_ref() != Some(n))
    }

    /// Whether the connected engine answers `system.info` (and so `system.restart`).
    pub const fn can_restart(&self) -> bool {
        matches!(self.info, Fetch::Ready(_))
    }
}

impl UiState {
    /// Marks a restart as started (button press or a `restarting` status event).
    pub fn begin_engine_restart(&mut self) {
        if matches!(self.engine.restart, RestartPhase::Idle) {
            self.engine.restart = RestartPhase::Requested {
                from: self.engine.info.ready().map(|i| i.version.clone()),
            };
        }
    }

    /// Records that the connection to `klangd` dropped.
    pub fn engine_connection_lost(&mut self) {
        self.engine.metrics = Fetch::Idle;
        if let RestartPhase::Requested { from } = &mut self.engine.restart {
            self.engine.restart = RestartPhase::Down { from: from.take() };
        }
    }

    /// Applies a `system.info` answer; `None` means the daemon does not support it.
    ///
    /// The first answer after a restart's disconnect finishes the restart with a toast.
    pub fn apply_daemon_info(&mut self, info: Option<DaemonInfo>) {
        let now = info.as_ref().map(|i| i.version.clone());
        self.engine.info = info.map_or_else(
            || Fetch::Failed("This klangd version does not report engine details.".to_owned()),
            Fetch::Ready,
        );
        if let RestartPhase::Down { from } = &self.engine.restart {
            let toast = match (from, now) {
                (Some(before), Some(after)) if *before != after => {
                    format!("Engine updated to {after}")
                }
                _ => "Engine restarted".to_owned(),
            };
            self.engine.restart = RestartPhase::Idle;
            self.set_toast(toast);
        }
    }

    /// Applies a `system.metrics` answer; `None` means the daemon does not support it.
    pub fn apply_system_metrics(&mut self, metrics: Option<SystemMetrics>) {
        self.engine.metrics = metrics.map_or_else(
            || Fetch::Failed("This klangd version does not report performance metrics.".to_owned()),
            Fetch::Ready,
        );
    }

    /// A restart request was refused; drops back to idle with a toast.
    pub fn engine_restart_failed(&mut self, error: &str) {
        self.engine.restart = RestartPhase::Idle;
        self.set_toast(format!("Could not restart the engine: {error}"));
    }

    /// Hides the banner's current notice for the rest of the session.
    pub fn dismiss_restart_banner(&mut self) {
        self.engine.dismissed = self.engine.notice();
    }
}

/// "Installed from" label.
pub(crate) const fn install_source_label(source: InstallSource) -> &'static str {
    match source {
        InstallSource::Nix => "Nix",
        InstallSource::Flatpak => "Flatpak",
        InstallSource::SystemPackage => "System package",
        InstallSource::Manual => "Manual install",
        InstallSource::Development => "Development build",
        InstallSource::Unknown => "Unknown",
    }
}

/// Supervisor label.
pub(crate) const fn supervisor_label(supervisor: Supervisor) -> &'static str {
    match supervisor {
        Supervisor::Systemd => "systemd",
        Supervisor::None => "Not supervised",
    }
}

/// Where updates for `source` come from (no network calls involved).
pub(crate) const fn update_guidance(source: InstallSource) -> &'static str {
    match source {
        InstallSource::Nix => "Updated through your Nix configuration.",
        InstallSource::SystemPackage => {
            "Updated by your package manager (pacman, an AUR helper, ...)."
        }
        InstallSource::Flatpak => "Updated by Flatpak.",
        InstallSource::Development => "Development build.",
        InstallSource::Manual => "Download new releases from GitHub.",
        InstallSource::Unknown => "Klang could not tell how this engine was installed.",
    }
}

/// Human-readable role label for a process in `system.metrics`.
pub(crate) const fn process_kind_label(kind: ProcessKind) -> &'static str {
    match kind {
        ProcessKind::Daemon => "Daemon",
        ProcessKind::Service => "Service",
        ProcessKind::Plugin => "Plugin",
        ProcessKind::Client => "Client",
    }
}

/// Formats a byte count cleanly with binary units (`512 B`, `840 KiB`, `18.4 MiB`, `1.2 GiB`).
pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        let tenths = bytes.saturating_mul(10) / GIB;
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    } else if bytes >= MIB {
        let tenths = bytes.saturating_mul(10) / MIB;
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    } else if bytes >= KIB {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Coarse uptime: `45 s`, `12 min`, `3 h 12 min`, `2 d 4 h`.
pub(crate) fn format_uptime(secs: u64) -> String {
    let (days, hours, mins) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    if days > 0 {
        format!("{days} d {hours} h")
    } else if hours > 0 {
        format!("{hours} h {mins} min")
    } else if mins > 0 {
        format!("{mins} min")
    } else {
        format!("{secs} s")
    }
}

impl UiState {
    /// Demo engine info for scenes: `engine` running, this GUI at `gui`.
    pub(crate) fn demo_engine(&mut self, gui: &str, engine: &str) {
        gui.clone_into(&mut self.engine.gui_version);
        engine.clone_into(&mut self.daemon_version);
        self.engine.info = Fetch::Ready(DaemonInfo {
            version: engine.to_owned(),
            protocol: "1".to_owned(),
            pid: 4242,
            uptime_secs: 3 * 3_600 + 12 * 60,
            executable: Some("/usr/bin/klangd".to_owned()),
            install_source: InstallSource::SystemPackage,
            supervisor: Supervisor::Systemd,
            binary_replaced: false,
            resumed: false,
        });
        let daemon_rss = 18 * 1024 * 1024 + 400 * 1024;
        let control_rss = 6 * 1024 * 1024 + 200 * 1024;
        let gui_rss = 34 * 1024 * 1024 + 800 * 1024;
        self.engine.metrics = Fetch::Ready(SystemMetrics {
            audio: AudioStatus {
                pipewire_connected: self.connected,
                sample_rate: self.sample_rate_hz,
                quantum: self.quantum,
                latency_ms: 5.333,
                xruns: 0,
                dsp_cpu_percent: 1.8,
                active_profile: self.active_profile.clone(),
                revision: self.revision,
            },
            total_rss_bytes: daemon_rss + control_rss + gui_rss,
            processes: vec![
                ProcessMetrics {
                    name: "klangd".to_owned(),
                    kind: ProcessKind::Daemon,
                    pid: 4242,
                    rss_bytes: daemon_rss,
                },
                ProcessMetrics {
                    name: "klang-control".to_owned(),
                    kind: ProcessKind::Service,
                    pid: 4310,
                    rss_bytes: control_rss,
                },
                ProcessMetrics {
                    name: "klang-gui".to_owned(),
                    kind: ProcessKind::Client,
                    pid: 4388,
                    rss_bytes: gui_rss,
                },
            ],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(version: &str) -> DaemonInfo {
        DaemonInfo {
            version: version.to_owned(),
            protocol: "1".to_owned(),
            pid: 1,
            uptime_secs: 0,
            executable: None,
            install_source: InstallSource::Manual,
            supervisor: Supervisor::None,
            binary_replaced: false,
            resumed: false,
        }
    }

    fn replaced(version: &str) -> DaemonInfo {
        DaemonInfo {
            binary_replaced: true,
            ..info(version)
        }
    }

    #[test]
    fn restart_notice_follows_versions_and_replaced_binary() {
        assert_eq!(restart_notice("0.3.2", &info("0.3.2")), None);
        assert_eq!(
            restart_notice("0.4.0", &info("0.3.2")),
            Some(RestartNotice::EngineOutdated {
                installed: "0.4.0".to_owned(),
                running: "0.3.2".to_owned(),
            })
        );
        assert_eq!(
            restart_notice("0.3.2", &replaced("0.3.2")),
            Some(RestartNotice::BinaryReplaced {
                running: "0.3.2".to_owned(),
            })
        );
        let stale_gui = restart_notice("0.3.2", &info("0.4.0")).unwrap();
        assert!(!stale_gui.engine_restart());
        assert!(stale_gui.message().contains("Restart Klang"));
        // A replaced binary still needs an engine restart even when this window is older.
        assert!(
            restart_notice("0.3.2", &replaced("0.4.0"))
                .unwrap()
                .engine_restart()
        );
        assert_eq!(restart_notice("dev", &info("0.3.2")), None);
    }

    #[test]
    fn notice_messages_have_no_em_dashes() {
        for notice in [
            RestartNotice::EngineOutdated {
                installed: "0.4.0".to_owned(),
                running: "0.3.2".to_owned(),
            },
            RestartNotice::BinaryReplaced {
                running: "0.3.2".to_owned(),
            },
            RestartNotice::GuiOutdated {
                gui: "0.3.2".to_owned(),
                engine: "0.4.0".to_owned(),
            },
        ] {
            assert!(!notice.message().contains('\u{2014}'));
        }
        assert_eq!(
            RestartNotice::EngineOutdated {
                installed: "0.4.0".to_owned(),
                running: "0.3.2".to_owned(),
            }
            .message(),
            "Klang 0.4.0 is installed, the engine is running 0.3.2."
        );
    }

    #[test]
    fn older_daemon_without_system_info_shows_no_banner() {
        let mut state = UiState::default();
        state.apply_daemon_info(None);
        assert!(matches!(state.engine.info, Fetch::Failed(_)));
        assert_eq!(state.engine.banner(), None);
        assert!(!state.engine.can_restart());
    }

    #[test]
    fn banner_dismissal_lasts_until_the_notice_changes() {
        let mut state = UiState::default();
        state.engine.gui_version = "0.4.0".to_owned();
        state.apply_daemon_info(Some(info("0.3.2")));
        assert!(state.engine.banner().is_some());
        state.dismiss_restart_banner();
        assert_eq!(state.engine.banner(), None);
        state.apply_daemon_info(Some(info("0.3.1")));
        assert!(state.engine.banner().is_some(), "a different notice shows");
    }

    #[test]
    fn restart_finishes_on_first_info_after_disconnect() {
        let mut state = UiState::default();
        state.engine.gui_version = "0.4.0".to_owned();
        state.apply_daemon_info(Some(info("0.3.2")));
        state.push_command(crate::state::UiCommand::RestartEngine);
        assert!(state.engine.restarting());
        assert_eq!(state.engine.banner(), None, "banner hides while restarting");

        // An answer from the old connection does not finish the restart.
        state.apply_daemon_info(Some(info("0.3.2")));
        assert!(state.engine.restarting());

        state.engine_connection_lost();
        state.apply_daemon_info(Some(info("0.4.0")));
        assert!(!state.engine.restarting());
        assert_eq!(state.toast.as_deref(), Some("Engine updated to 0.4.0"));
        assert_eq!(state.engine.notice(), None);
    }

    #[test]
    fn restart_without_version_change_says_restarted() {
        let mut state = UiState::default();
        state.apply_daemon_info(Some(replaced("0.3.2")));
        state.begin_engine_restart();
        state.engine_connection_lost();
        state.apply_daemon_info(Some(info("0.3.2")));
        assert_eq!(state.toast.as_deref(), Some("Engine restarted"));
    }

    #[test]
    fn failed_restart_returns_to_idle() {
        let mut state = UiState::default();
        state.begin_engine_restart();
        state.engine_restart_failed("method not found");
        assert!(!state.engine.restarting());
        assert!(state.toast.as_deref().unwrap().contains("method not found"));
    }

    #[test]
    fn formats_uptime_coarsely() {
        assert_eq!(format_uptime(45), "45 s");
        assert_eq!(format_uptime(12 * 60 + 5), "12 min");
        assert_eq!(format_uptime(3 * 3_600 + 12 * 60), "3 h 12 min");
        assert_eq!(format_uptime(2 * 86_400 + 4 * 3_600 + 59), "2 d 4 h");
    }

    #[test]
    fn formats_bytes_with_binary_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(840 * 1024), "840 KiB");
        assert_eq!(format_bytes(18 * 1024 * 1024 + 410 * 1024), "18.4 MiB");
        assert_eq!(format_bytes(1_288_490_189), "1.2 GiB");
    }
}
