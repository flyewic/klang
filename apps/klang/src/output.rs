//! Human-readable and `--json` output formatting for `klang` CLI.
#![expect(clippy::print_stdout, reason = "CLI stdout rendering")]

use anyhow::Result;
use klang_protocol::{
    AppStreamInfo, AudioStatus, EventNotification, HistoryEntry, NodeInfo, ProfileSummary,
    RoutingRule, VirtualNodeInfo,
};
use serde::Serialize;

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
    let profile = status.active_profile.as_deref().unwrap_or("none");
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

pub(crate) fn print_nodes(nodes: &[NodeInfo]) {
    if nodes.is_empty() {
        println!("(no nodes)");
        return;
    }
    for node in nodes {
        let mute = if node.muted { " [M]" } else { "" };
        let managed = if node.klang_managed { " *" } else { "" };
        println!(
            "{:>4}  {:<14?}  {:<24}  {:>8}{mute}{managed}  ({})",
            node.id, node.kind, node.name, node.gain_db, node.label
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
            node.id,
            node.kind,
            node.gain_db,
            node.dsp_chain.len(),
            node.label
        );
    }
}

fn format_app_target(app: &AppStreamInfo) -> String {
    app.target_virtual_id
        .clone()
        .or_else(|| app.target_node_id.map(|id| id.to_string()))
        .unwrap_or_else(|| "unassigned".to_owned())
}

pub(crate) fn print_apps(apps: &[AppStreamInfo]) {
    if apps.is_empty() {
        println!("(no active app streams)");
        return;
    }
    for app in apps {
        let target = format_app_target(app);
        let bin = app.binary.as_deref().unwrap_or("-");
        println!(
            "{:>4}  {:<20}  ({bin}) -> {target}",
            app.node_id, app.app_name
        );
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
            rule.id, rule.match_field, rule.pattern, rule.target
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
        println!("{marker} {}", profile.name);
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
            entry.revision, entry.source, entry.label
        );
    }
}

pub(crate) fn print_event(event: &EventNotification) {
    println!(
        "rev {} [{:?} / {:?}] {}",
        event.revision, event.topic, event.source, event.payload
    );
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
            binary: Some("firefox".to_owned()),
            media_role: None,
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
}
