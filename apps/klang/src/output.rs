//! Human-readable and `--json` output formatting for `klang` CLI.
#![expect(clippy::print_stdout, reason = "CLI stdout rendering")]

use std::borrow::Cow;

use anyhow::Result;
use klang_protocol::{
    AppStreamInfo, AudioStatus, EventNotification, HistoryEntry, InstallSource, NodeInfo,
    ProfileSummary, RestartMode, RestartResult, RoutingRule, Supervisor, VirtualNodeInfo,
};
use serde::Serialize;

pub(crate) fn sanitize_terminal(text: &str) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut sanitized = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            for escaped in ch.escape_default() {
                sanitized.push(escaped);
            }
        } else {
            sanitized.push(ch);
        }
    }
    Cow::Owned(sanitized)
}

pub(crate) fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

pub(crate) fn print_json_line<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

pub(crate) fn print_status(status: &AudioStatus) {
    let pw = if status.pipewire_connected {
        "live"
    } else {
        "mock"
    };
    let profile = sanitize_terminal(status.active_profile.as_deref().unwrap_or("none"));
    println!(
        "pipewire: {pw} | rate: {} Hz | quantum: {} ({:.2} ms) | xruns: {} | dsp: {:.1}% | profile: {profile} | rev: {}",
        status.sample_rate,
        status.quantum,
        status.latency_ms,
        status.xruns,
        status.dsp_cpu_percent,
        status.revision
    );
}

pub(crate) fn print_engine_report(report: &crate::commands::EngineReport) {
    let daemon = &report.daemon;
    let source = match daemon.install_source {
        InstallSource::Nix => "Nix",
        InstallSource::Flatpak => "Flatpak",
        InstallSource::SystemPackage => "system package",
        InstallSource::Manual => "manual install",
        InstallSource::Development => "development build",
        InstallSource::Unknown => "unknown",
    };
    let supervisor = match daemon.supervisor {
        Supervisor::Systemd => "systemd",
        Supervisor::None => "none",
    };
    println!(
        "engine: {} (pid {}, up {}s) | cli: {} | installed from: {source} | supervisor: {supervisor}",
        sanitize_terminal(&daemon.version),
        daemon.pid,
        daemon.uptime_secs,
        report.cli_version,
    );
    if let Some(exe) = &daemon.executable {
        println!("binary: {}", sanitize_terminal(exe));
    }
    if report.restart_pending {
        println!("A newer engine is installed. Run `klang engine restart` to switch to it.");
    } else if report.cli_outdated {
        println!("This klang CLI is older than the engine; your PATH may point at an old copy.");
    }
    println!("updates: {}", update_hint(daemon.install_source));
}

const fn update_hint(source: InstallSource) -> &'static str {
    match source {
        InstallSource::Nix => {
            "through your Nix configuration (update the flake input, then rebuild)"
        }
        InstallSource::Flatpak => "through Flatpak (`flatpak update`)",
        InstallSource::SystemPackage => "through your package manager (pacman, an AUR helper, ...)",
        InstallSource::Manual => {
            "download a release from https://github.com/flyewic/klang/releases"
        }
        InstallSource::Development => "rebuild from source",
        InstallSource::Unknown => "however you installed Klang",
    }
}

pub(crate) fn print_restart_requested(result: RestartResult) {
    let how = match result.mode {
        RestartMode::Systemd => "systemd will start it again",
        RestartMode::Exec => "it will re-execute in place",
    };
    println!("Restarting klangd ({how}).");
}

pub(crate) fn print_restart_report(report: &crate::commands::RestartReport) {
    let now = sanitize_terminal(&report.daemon.version);
    let before = sanitize_terminal(&report.previous_version);
    if now == before {
        println!("klangd {now} is back (pid {}).", report.daemon.pid);
    } else {
        println!(
            "klangd updated {before} -> {now} (pid {}).",
            report.daemon.pid
        );
    }
    if !report.daemon.resumed {
        println!("Live state was not restored; the saved profile was loaded instead.");
    }
}

pub(crate) fn print_nodes(nodes: &[NodeInfo]) {
    if nodes.is_empty() {
        println!("(no nodes)");
        return;
    }
    for node in nodes {
        let mute = if node.muted { " [M]" } else { "" };
        let managed = if node.klang_managed { " *" } else { "" };
        let fx = if node.dsp_chain.is_empty() {
            String::new()
        } else {
            format!(" fx={}", node.dsp_chain.len())
        };
        println!(
            "{:>4}  {:<14?}  {:<24}  {:>8}{mute}{managed}{fx}  ({})",
            node.id,
            node.kind,
            sanitize_terminal(&node.name),
            node.gain_db,
            sanitize_terminal(&node.label)
        );
    }
}

pub(crate) fn print_virtual_nodes(nodes: &[VirtualNodeInfo]) {
    if nodes.is_empty() {
        println!("(no virtual nodes)");
        return;
    }
    for node in nodes {
        let mute = if node.muted { " [M]" } else { "" };
        let solo = if node.solo { " [S]" } else { "" };
        println!(
            "{:<16}  {:<6?}  {:>8}{mute}{solo}  fx={}  ({})",
            sanitize_terminal(&node.id),
            node.kind,
            node.gain_db,
            node.dsp_chain.len(),
            sanitize_terminal(&node.label)
        );
    }
}

fn format_app_target(app: &AppStreamInfo) -> String {
    app.target_virtual_id
        .clone()
        .or_else(|| app.target_node_id.map(|id| id.to_string()))
        .unwrap_or_else(|| "unassigned".to_owned())
}

fn format_app_line(app: &AppStreamInfo) -> String {
    let target = format_app_target(app);
    let bin = app.binary.as_deref().unwrap_or("-");
    format!(
        "{:>4}  {:<20}  ({}) -> {}",
        app.node_id,
        sanitize_terminal(&app.app_name),
        sanitize_terminal(bin),
        sanitize_terminal(&target)
    )
}

pub(crate) fn print_apps(apps: &[AppStreamInfo]) {
    if apps.is_empty() {
        println!("(no active app streams)");
        return;
    }
    for app in apps {
        println!("{}", format_app_line(app));
    }
}

pub(crate) fn print_rules(rules: &[RoutingRule]) {
    if rules.is_empty() {
        println!("(no routing rules)");
        return;
    }
    for rule in rules {
        println!(
            "{:<12}  [{:?}] {} -> {}",
            sanitize_terminal(&rule.id),
            rule.match_field,
            sanitize_terminal(&rule.pattern),
            sanitize_terminal(&rule.target)
        );
    }
}

pub(crate) fn print_profiles(profiles: &[ProfileSummary]) {
    if profiles.is_empty() {
        println!("(no saved profiles)");
        return;
    }
    for profile in profiles {
        let marker = if profile.active { "*" } else { " " };
        println!("{marker} {}", sanitize_terminal(&profile.name));
    }
}

pub(crate) fn print_history(entries: &[HistoryEntry]) {
    if entries.is_empty() {
        println!("(history empty)");
        return;
    }
    for entry in entries {
        println!(
            "rev {:<5}  [{:?}]  {}",
            entry.revision,
            entry.source,
            sanitize_terminal(&entry.label)
        );
    }
}

pub(crate) fn print_event(event: &EventNotification) {
    let payload = event.payload.to_string();
    println!(
        "rev {} [{:?} / {:?}] {}",
        event.revision,
        event.topic,
        event.source,
        sanitize_terminal(&payload)
    );
}

pub(crate) fn print_midi_state(state: &klang_protocol::MidiState) {
    println!(
        "MIDI: {}  deadband={}  ports={}  bindings={}",
        if state.available {
            "available"
        } else {
            "unavailable"
        },
        state.idle_deadband,
        state.ports.len(),
        state.bindings.len(),
    );
    if !state.ports.is_empty() {
        println!("\nPorts:");
        for p in &state.ports {
            let status = if p.enabled { "enabled " } else { "disabled" };
            println!(
                "  {:<8}  {:<6}  {}",
                status,
                sanitize_terminal(&p.id),
                sanitize_terminal(&p.name)
            );
        }
    }
    if !state.bindings.is_empty() {
        println!("\nBindings:");
        for b in &state.bindings {
            let status = if b.enabled { "on " } else { "off" };
            let label = b.label.as_deref().unwrap_or("-");
            let trigger = b.matcher.display_label();
            println!(
                "  {:<8}  {}  {:<16}  {}",
                sanitize_terminal(&b.id),
                status,
                sanitize_terminal(&trigger),
                sanitize_terminal(label),
            );
        }
    }
    if let Some(last) = &state.last_input {
        println!(
            "\nLast input: {} ({})",
            sanitize_terminal(&last.summary),
            sanitize_terminal(&last.port_name),
        );
    }
}

#[cfg(test)]
mod tests {
    use klang_protocol::NodeId;

    use super::*;

    fn sample_app(
        target_node_id: Option<NodeId>,
        target_virtual_id: Option<&str>,
    ) -> AppStreamInfo {
        AppStreamInfo {
            node_id: NodeId(101),
            app_name: "Firefox".to_owned(),
            direction: klang_protocol::StreamDirection::StreamOut,
            media_name: None,
            binary: Some("firefox".to_owned()),
            media_role: None,
            gain_db: 0.0,
            muted: false,
            pid: None,
            icon_name: None,
            target_node_id,
            target_virtual_id: target_virtual_id.map(ToOwned::to_owned),
        }
    }

    #[test]
    fn format_app_target_prefers_virtual_id_then_node_id_then_unassigned() {
        assert_eq!(
            format_app_target(&sample_app(Some(NodeId(42)), Some("comms"))),
            "comms"
        );
        assert_eq!(format_app_target(&sample_app(Some(NodeId(42)), None)), "42");
        assert_eq!(format_app_target(&sample_app(None, None)), "unassigned");
    }

    #[test]
    fn sanitize_terminal_borrows_clean_text_and_escapes_control_chars() {
        let clean = sanitize_terminal("Firefox Nightly - 日本語");
        assert!(matches!(clean, Cow::Borrowed("Firefox Nightly - 日本語")));

        let ansi = sanitize_terminal("App\x1b[31mRed\x1b]0;title\x07\r\n\u{009b}2J\x7f");
        assert_eq!(
            ansi,
            r"App\u{1b}[31mRed\u{1b}]0;title\u{7}\r\n\u{9b}2J\u{7f}"
        );
        assert!(!ansi.chars().any(char::is_control));
    }

    #[test]
    fn format_app_line_escapes_control_sequences_in_metadata() {
        let app = AppStreamInfo {
            node_id: NodeId(7),
            app_name: "Evil\x1b[2JApp".to_owned(),
            direction: klang_protocol::StreamDirection::StreamOut,
            media_name: None,
            binary: Some("evil\rbin".to_owned()),
            media_role: None,
            gain_db: 0.0,
            muted: false,
            pid: None,
            icon_name: None,
            target_node_id: None,
            target_virtual_id: Some("sink\nfake".to_owned()),
        };

        let line = format_app_line(&app);
        assert!(!line.chars().any(char::is_control));
        assert!(line.contains(r"Evil\u{1b}[2JApp"));
        assert!(line.contains(r"(evil\rbin)"));
        assert!(line.contains(r"-> sink\nfake"));
    }
}
