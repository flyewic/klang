//! On-demand audio and per-process memory metrics for `system.metrics`.
//!
//! No background polling runs here: `/proc/<pid>/status` is only read when a client
//! explicitly calls `system.metrics`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt as _;

use klang_protocol::{AudioStatus, PluginInfo, ProcessKind, ProcessMetrics, SystemMetrics};

/// Maximum bytes reported for a client-derived process name in metrics.
const MAX_METRIC_NAME_BYTES: usize = 128;

/// Collects a point-in-time [`SystemMetrics`] snapshot from `audio`, `klangd` itself,
/// registered services, supervised plugins, and connected clients.
///
/// Entries are deduplicated by OS PID using role precedence
/// (`Daemon > Service > Plugin > Client`) so a process holding both a client and service
/// connection (or a supervised plugin that also registered a service) is counted once.
pub(crate) fn collect_system_metrics(
    audio: AudioStatus,
    services: Vec<(String, u32)>,
    plugins: &[PluginInfo],
    clients: Vec<(String, u32)>,
) -> SystemMetrics {
    let mut by_pid: BTreeMap<u32, (ProcessKind, String)> = BTreeMap::new();

    // Insert from lowest to highest precedence so higher-precedence roles win on the same PID.
    for (name, pid) in clients {
        by_pid.insert(pid, (ProcessKind::Client, normalize_client_name(&name)));
    }
    for plugin in plugins {
        if let Some(pid) = plugin.pid {
            by_pid.insert(pid, (ProcessKind::Plugin, plugin.id.clone()));
        }
    }
    for (name, pid) in services {
        by_pid.insert(pid, (ProcessKind::Service, name));
    }
    by_pid.insert(
        std::process::id(),
        (ProcessKind::Daemon, "klangd".to_owned()),
    );

    let self_uid = fs::metadata("/proc/self").ok().map(|m| m.uid());
    build_metrics(audio, by_pid, |pid| read_rss_bytes(pid, self_uid))
}

fn build_metrics<F>(
    audio: AudioStatus,
    by_pid: BTreeMap<u32, (ProcessKind, String)>,
    mut rss_reader: F,
) -> SystemMetrics
where
    F: FnMut(u32) -> Option<u64>,
{
    let mut processes: Vec<ProcessMetrics> = by_pid
        .into_iter()
        .filter_map(|(pid, (kind, name))| {
            let rss_bytes = rss_reader(pid)?;
            Some(ProcessMetrics {
                name,
                kind,
                pid,
                rss_bytes,
            })
        })
        .collect();

    processes.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.pid.cmp(&b.pid))
    });

    let total_rss_bytes = processes
        .iter()
        .fold(0_u64, |acc, p| acc.saturating_add(p.rss_bytes));

    SystemMetrics {
        audio,
        total_rss_bytes,
        processes,
    }
}

/// Strips a `/version` suffix from client names like `"klang-gui/0.2.0"` and bounds length.
fn normalize_client_name(raw: &str) -> String {
    let base = raw.split('/').next().unwrap_or(raw).trim();
    if base.is_empty() {
        return "client".to_owned();
    }
    let end = base.floor_char_boundary(MAX_METRIC_NAME_BYTES);
    base.get(..end).unwrap_or(base).to_owned()
}

/// Reads resident set size (`VmRSS`) in bytes from `/proc/<pid>/status`.
///
/// If `expected_uid` is known, verifies that `/proc/<pid>` is owned by the same user so a
/// recycled PID owned by another user is never reported under a Klang service name.
fn read_rss_bytes(pid: u32, expected_uid: Option<u32>) -> Option<u64> {
    let proc_dir = format!("/proc/{pid}");
    if let Some(uid) = expected_uid
        && fs::metadata(&proc_dir).ok()?.uid() != uid
    {
        return None;
    }
    let status = fs::read_to_string(format!("{proc_dir}/status")).ok()?;
    parse_vm_rss_bytes(&status)
}

/// Parses the `VmRSS:` line from Linux `/proc/<pid>/status` into bytes.
fn parse_vm_rss_bytes(status: &str) -> Option<u64> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return kib.checked_mul(1024);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use klang_protocol::{PluginRestartPolicy, PluginRuntimeState, Revision};

    use super::*;

    fn sample_audio() -> AudioStatus {
        AudioStatus {
            pipewire_connected: true,
            sample_rate: 48_000,
            quantum: 256,
            latency_ms: 5.333,
            xruns: 0,
            dsp_cpu_percent: 1.5,
            active_profile: Some("default".to_owned()),
            revision: Revision(1),
        }
    }

    #[test]
    fn parses_vm_rss_kib_to_bytes() {
        let status = "Name:\tklangd\nVmPeak:\t120000 kB\nVmRSS:\t   18432 kB\nThreads:\t4\n";
        assert_eq!(parse_vm_rss_bytes(status), Some(18_432 * 1024));
        assert_eq!(parse_vm_rss_bytes("Name:\tklangd\n"), None);
        assert_eq!(parse_vm_rss_bytes("VmRSS:\tnot-a-number kB\n"), None);
    }

    #[test]
    fn reads_current_process_rss_on_linux() {
        let self_uid = fs::metadata("/proc/self").ok().map(|m| m.uid());
        let rss = read_rss_bytes(std::process::id(), self_uid).expect("current process VmRSS");
        assert!(rss > 0);
        // A mismatched UID is rejected.
        let wrong_uid = self_uid.map(|u| u.wrapping_add(1));
        assert_eq!(read_rss_bytes(std::process::id(), wrong_uid), None);
    }

    #[test]
    fn deduplicates_pids_by_role_precedence_and_sorts() {
        let mut by_pid = BTreeMap::new();
        by_pid.insert(
            300,
            (
                ProcessKind::Client,
                normalize_client_name("klang-gui/0.2.0"),
            ),
        );
        by_pid.insert(200, (ProcessKind::Service, "klang-control".to_owned()));
        by_pid.insert(250, (ProcessKind::Plugin, "obs-bridge".to_owned()));
        by_pid.insert(100, (ProcessKind::Daemon, "klangd".to_owned()));

        let metrics = build_metrics(sample_audio(), by_pid, |pid| match pid {
            100 => Some(20_000),
            200 => Some(10_000),
            250 => Some(5_000),
            300 => Some(40_000),
            _ => None,
        });

        assert_eq!(metrics.total_rss_bytes, 75_000);
        let names: Vec<(&str, ProcessKind)> = metrics
            .processes
            .iter()
            .map(|p| (p.name.as_str(), p.kind))
            .collect();
        assert_eq!(
            names,
            [
                ("klangd", ProcessKind::Daemon),
                ("klang-control", ProcessKind::Service),
                ("obs-bridge", ProcessKind::Plugin),
                ("klang-gui", ProcessKind::Client),
            ]
        );
    }

    #[test]
    fn normalize_client_name_bounds_length_at_char_boundary() {
        let huge = format!("{}é", "x".repeat(MAX_METRIC_NAME_BYTES - 1));
        let normalized = normalize_client_name(&huge);
        assert!(normalized.len() <= MAX_METRIC_NAME_BYTES);
        assert!(normalized.is_char_boundary(normalized.len()));
        assert_eq!(normalize_client_name("klang-gui/0.2.0"), "klang-gui");
        assert_eq!(normalize_client_name("   "), "client");
    }

    #[test]
    fn service_overrides_plugin_and_client_for_same_pid() {
        let self_pid = std::process::id();
        let plugins = vec![PluginInfo {
            id: "control-plugin".to_owned(),
            name: "Control".to_owned(),
            version: "0.1.0".to_owned(),
            description: String::new(),
            api_version: "1".to_owned(),
            restart: PluginRestartPolicy::OnFailure,
            enabled: true,
            state: PluginRuntimeState::Running,
            pid: Some(self_pid),
            restarts: 0,
            last_error: None,
        }];
        let metrics = collect_system_metrics(
            sample_audio(),
            vec![("klang-control".to_owned(), self_pid)],
            &plugins,
            vec![("klang-gui/0.2.0".to_owned(), self_pid)],
        );
        assert_eq!(metrics.processes.len(), 1);
        assert_eq!(metrics.processes[0].kind, ProcessKind::Daemon);
        assert_eq!(metrics.processes[0].name, "klangd");
    }
}
