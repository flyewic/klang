//! RPC payloads for the `system.*` namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::graph::{LinkInfo, NodeInfo};
use super::profile_history::ProfileSummary;
use super::routing::{AppStreamInfo, RoutingRule};
use super::virtual_node::VirtualNodeInfo;
use crate::types::{ClientSource, NodeId, Revision};

/// Parameters for `system.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloParams {
    /// Requested protocol version (e.g. `"1.0"`).
    pub protocol: String,
    /// Human-readable client name (e.g. `"klang-cli"`, `"klang-gui"`).
    pub client: String,
    /// Client attribution tag recorded in undo history and events.
    pub source: ClientSource,
}

/// Result returned by `system.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloResult {
    /// Negotiated protocol version.
    pub protocol: String,
    /// Running `klangd` crate version.
    pub daemon_version: String,
    /// Current authoritative state revision.
    pub revision: Revision,
    /// Advertised daemon capability flags (e.g. `"pipewire.live"`, `"dsp.inline"`).
    pub capabilities: Vec<String>,
}

/// Live audio engine health returned by `system.status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AudioStatus {
    /// Whether `klangd` is connected to a live PipeWire server (vs. mock/offline).
    pub pipewire_connected: bool,
    /// Active sample rate in Hz (e.g. `48000`).
    pub sample_rate: u32,
    /// Active PipeWire quantum in frames (e.g. `256`).
    pub quantum: u32,
    /// Estimated end-to-end audio latency in milliseconds (`quantum / sample_rate * 1000`).
    pub latency_ms: f32,
    /// Cumulative xrun count since daemon start.
    pub xruns: u64,
    /// Estimated DSP CPU utilization (`0.0..=100.0`).
    pub dsp_cpu_percent: f32,
    /// Currently active profile name, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    /// Current authoritative state revision.
    pub revision: Revision,
}

/// Full point-in-time daemon state returned by `system.snapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonSnapshot {
    /// Authoritative revision at which this snapshot was taken.
    pub revision: Revision,
    /// Live engine health and PipeWire parameters.
    pub status: AudioStatus,
    /// All known PipeWire nodes (hardware, streams, and Klang virtual nodes).
    pub nodes: Vec<NodeInfo>,
    /// Active PipeWire links.
    pub links: Vec<LinkInfo>,
    /// Klang-managed virtual sinks and sources.
    pub virtual_nodes: Vec<VirtualNodeInfo>,
    /// Active application audio streams and their current routing target.
    pub apps: Vec<AppStreamInfo>,
    /// Persistent auto-routing rules.
    pub rules: Vec<RoutingRule>,
    /// Saved profile summaries.
    pub profiles: Vec<ProfileSummary>,
    /// Current default audio sink node ID, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_sink: Option<NodeId>,
    /// Current default audio source node ID, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_source: Option<NodeId>,
}

/// How the running `klangd` binary was installed, guessed from its executable path.
///
/// Clients use this to explain where updates come from instead of offering an in-app updater
/// for installs a package manager owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstallSource {
    /// Nix store path (`/nix/store/...`), updated through the user's Nix configuration.
    Nix,
    /// Flatpak sandbox (`/app/...` or `FLATPAK_ID` set), updated by Flatpak.
    Flatpak,
    /// Distribution package under `/usr` (pacman, AUR helpers, apt, ...).
    SystemPackage,
    /// Unpacked release tarball or hand-copied binary (e.g. `~/.local/bin`).
    Manual,
    /// Cargo build output (`target/debug` or `target/release`).
    Development,
    /// The executable path could not be read.
    Unknown,
}

/// Process supervisor that will bring `klangd` back after `system.restart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Supervisor {
    /// Running as a systemd unit (`INVOCATION_ID` set); restarts exit with code `75` and let
    /// systemd start the unit's current `ExecStart`.
    Systemd,
    /// Started by hand or by a non-systemd launcher; restarts re-execute the binary in place.
    None,
}

/// Running daemon build and lifecycle details returned by `system.info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonInfo {
    /// Running `klangd` crate version.
    pub version: String,
    /// Protocol version this daemon speaks.
    pub protocol: String,
    /// Daemon process ID.
    pub pid: u32,
    /// Seconds since the daemon process started.
    pub uptime_secs: u64,
    /// Absolute path of the running executable, if readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// How the running binary was installed.
    pub install_source: InstallSource,
    /// Supervisor that restarts the daemon after `system.restart`.
    pub supervisor: Supervisor,
    /// `true` when the executable on disk was replaced or removed since this process started
    /// (a package upgrade landed), so a restart would pick up a different build.
    pub binary_replaced: bool,
    /// `true` when this process restored live state handed over by a previous `system.restart`.
    pub resumed: bool,
}

/// What a client should suggest after comparing its own build with [`DaemonInfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateState {
    /// Client and engine run the same build.
    Current,
    /// A newer engine is installed than the one running: suggest `system.restart`.
    EngineOutdated,
    /// The engine is newer than this client: the client itself should be restarted.
    ClientOutdated,
}

impl DaemonInfo {
    /// Compares this daemon with a client built as `client_version` (e.g.
    /// `env!("CARGO_PKG_VERSION")`). Clients ship in the same package as `klangd`, so a client
    /// newer than the daemon means an upgrade landed and the engine hasn't restarted yet.
    pub fn update_state(&self, client_version: &str) -> UpdateState {
        if self.binary_replaced {
            return UpdateState::EngineOutdated;
        }
        match (parse_version(client_version), parse_version(&self.version)) {
            (Some(client), Some(daemon)) if client > daemon => UpdateState::EngineOutdated,
            (Some(client), Some(daemon)) if client < daemon => UpdateState::ClientOutdated,
            _ => UpdateState::Current,
        }
    }
}

/// Parses the numeric `major.minor.patch` core of a version string, ignoring any `-pre` or
/// `+build` suffix. Returns `None` for anything else.
pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let core = raw
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// How `klangd` comes back after `system.restart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartMode {
    /// Exit with code `75`; systemd starts the unit again.
    Systemd,
    /// Re-execute the on-disk binary in place with the same arguments.
    Exec,
}

/// Result returned by `system.restart` before the daemon shuts down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RestartResult {
    /// How the daemon will come back.
    pub mode: RestartMode,
}

/// Parameters for `system.set_clock`.
///
/// Writes PipeWire's `settings` metadata (`clock.force-rate` / `clock.force-quantum`). Pass `0`
/// to clear a forced value back to PipeWire's automatic default, or omit (`null`) to leave it
/// unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetClockParams {
    /// Desired forced sample rate in Hz (`8_000..=384_000`), or `0` to reset to auto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Desired forced quantum in frames (`16..=8192`), or `0` to reset to auto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantum: Option<u32>,
}

/// Role of a process reported by `system.metrics`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    /// The central `klangd` daemon.
    Daemon,
    /// An external service registered via `services.register` (e.g. `klang-control`).
    Service,
    /// A Tier 1 integration plugin supervised by `klangd`.
    Plugin,
    /// A connected `control.sock` client (e.g. `klang-gui`, `klang-desktop`).
    Client,
}

/// On-demand resource snapshot for one Klang process returned by `system.metrics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessMetrics {
    /// Human-readable process or service name (e.g. `"klangd"`, `"klang-control"`, `"klang-gui"`).
    pub name: String,
    /// Process role within Klang.
    pub kind: ProcessKind,
    /// OS process ID.
    pub pid: u32,
    /// Resident set size (RSS) in bytes, read from `/proc/<pid>/status` (`VmRSS`).
    pub rss_bytes: u64,
}

/// On-demand audio latency and per-process memory metrics returned by `system.metrics`.
///
/// Collected lazily when requested (zero background polling when no client asks).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SystemMetrics {
    /// Live audio engine health, latency, xruns, and DSP CPU utilization.
    pub audio: AudioStatus,
    /// Sum of `rss_bytes` across all unique reported Klang processes.
    pub total_rss_bytes: u64,
    /// Unique running Klang processes (daemon, registered services, supervised plugins, and
    /// connected clients), deduplicated by PID.
    pub processes: Vec<ProcessMetrics>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(version: &str) -> DaemonInfo {
        DaemonInfo {
            version: version.to_owned(),
            protocol: crate::PROTOCOL_VERSION.to_owned(),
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
    fn parses_semver_cores_and_rejects_the_rest() {
        assert_eq!(parse_version("0.4.1"), Some((0, 4, 1)));
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3-rc.1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3+git.abc"), Some((1, 2, 3)));
        for bad in ["", "1", "1.2", "1.2.3.4", "a.b.c", "1.-2.3", "1..3"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn update_state_compares_client_and_engine_builds() {
        assert_eq!(info("0.3.0").update_state("0.3.0"), UpdateState::Current);
        assert_eq!(
            info("0.3.0").update_state("0.4.0"),
            UpdateState::EngineOutdated
        );
        assert_eq!(
            info("0.4.0").update_state("0.3.9"),
            UpdateState::ClientOutdated
        );
        assert_eq!(
            replaced("0.3.0").update_state("0.3.0"),
            UpdateState::EngineOutdated
        );
        assert_eq!(info("weird").update_state("0.3.0"), UpdateState::Current);
    }

    #[test]
    fn system_metrics_json_roundtrips() {
        let metrics = SystemMetrics {
            audio: AudioStatus {
                pipewire_connected: true,
                sample_rate: 48_000,
                quantum: 256,
                latency_ms: 5.333,
                xruns: 1,
                dsp_cpu_percent: 2.5,
                active_profile: Some("default".to_owned()),
                revision: Revision(12),
            },
            total_rss_bytes: 28 * 1024 * 1024,
            processes: vec![
                ProcessMetrics {
                    name: "klangd".to_owned(),
                    kind: ProcessKind::Daemon,
                    pid: 1001,
                    rss_bytes: 18 * 1024 * 1024,
                },
                ProcessMetrics {
                    name: "klang-control".to_owned(),
                    kind: ProcessKind::Service,
                    pid: 1002,
                    rss_bytes: 10 * 1024 * 1024,
                },
            ],
        };
        let json = serde_json::to_string(&metrics).unwrap();
        let back: SystemMetrics = serde_json::from_str(&json).unwrap();
        assert_eq!(back, metrics);
    }

    proptest::proptest! {
        #[test]
        fn version_parsing_never_panics(raw in "\\PC{0,40}") {
            let parsed = parse_version(&raw);
            proptest::prop_assert!(parsed.is_none() || raw.matches('.').count() >= 2);
        }
    }
}
