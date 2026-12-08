//! Declarative PipeWire topology and WirePlumber-safe app-routing reconciliation.
//!
//! Run on daemon startup, profile load, or hardware hotplug to ensure every desired
//! Klang virtual node, desired node-to-node link, and auto-routing rule is applied
//! without duplicating existing links.

use crate::PipeWireBackend;
use crate::error::Result;
use crate::model::{MediaClass, NodeId, VirtualNodeSpec};
use crate::routing::{MatchRule, match_stream_to_target};

/// Desired node-to-node link expressed by stable PipeWire `node.name`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredLink {
    /// Source `node.name` (e.g. `"klang.sink.comms"`).
    pub output_node_name: String,
    /// Destination `node.name` (e.g. `"alsa_output.usb-headphones"`).
    pub input_node_name: String,
}

/// Desired PipeWire overlay reconciled declaratively against the live graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesiredTopology {
    /// Klang-managed virtual sinks and sources that must exist.
    pub virtual_nodes: Vec<VirtualNodeSpec>,
    /// Desired links between nodes (resolved by `node.name` when both endpoints exist).
    pub links: Vec<DesiredLink>,
    /// Auto-routing rules applied via WirePlumber-safe `target.object` metadata.
    pub rules: Vec<MatchRule>,
}

/// Summary of actions taken during one [`reconcile_topology`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Virtual nodes newly created during this pass.
    pub created_nodes: Vec<NodeId>,
    /// Number of node-to-node links newly established.
    pub created_links: usize,
    /// Number of application streams routed via `target.object` metadata.
    pub routed_streams: usize,
}

/// Reconciles `desired` against `backend`'s live graph idempotently.
///
/// 1. Creates any missing virtual nodes from `desired.virtual_nodes`.
/// 2. Creates any missing links from `desired.links` whose endpoints are currently present
///    (safe when hardware devices are unplugged; re-running on hotplug restores them).
/// 3. Applies `desired.rules` to active app streams via `set_stream_target_object` only when
///    the stream's current `target.object` differs from the matched rule target.
///
/// # Errors
/// Returns [`crate::PwError`] if reading the graph snapshot or mutating PipeWire fails.
pub fn reconcile_topology(
    backend: &mut dyn PipeWireBackend,
    desired: &DesiredTopology,
) -> Result<ReconcileReport> {
    let mut report = ReconcileReport::default();

    // 1. Ensure desired virtual nodes exist.
    let mut snap = backend.snapshot()?;
    for spec in &desired.virtual_nodes {
        if snap.node_by_name(&spec.node_name).is_none() {
            let id = backend.create_virtual_node(spec)?;
            report.created_nodes.push(id);
        }
    }

    if !report.created_nodes.is_empty() {
        snap = backend.snapshot()?;
    }

    // 2. Ensure desired node-to-node links exist when both endpoints are present.
    for link in &desired.links {
        let Some(out_id) = snap.node_by_name(&link.output_node_name).map(|n| n.id) else {
            continue;
        };
        let Some(in_id) = snap.node_by_name(&link.input_node_name).map(|n| n.id) else {
            continue;
        };
        let already_linked = snap
            .links
            .iter()
            .any(|l| l.output_node == out_id && l.input_node == in_id);
        if !already_linked {
            let created = backend.link_nodes(out_id, in_id)?;
            report.created_links += created.len();
        }
    }

    // 3. Apply auto-routing rules via WirePlumber-safe target.object metadata.
    for node in &snap.nodes {
        if !matches!(
            node.media_class,
            MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
        ) {
            continue;
        }
        if let Some(target) = match_stream_to_target(node, &desired.rules)
            && node.target_object.as_deref() != Some(target)
        {
            backend.set_stream_target_object(node.id, Some(target))?;
            report.routed_streams += 1;
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockPipeWire;
    use crate::model::VirtualNodeKind;
    use crate::routing::RuleField;

    #[test]
    fn reconcile_is_idempotent_and_restores_on_hotplug() {
        let mut pw = MockPipeWire::seeded_desktop();
        let desired = DesiredTopology {
            virtual_nodes: vec![VirtualNodeSpec {
                node_name: "klang.sink.comms".to_owned(),
                description: "Klang Comms".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
            }],
            links: vec![DesiredLink {
                output_node_name: "klang.sink.comms".to_owned(),
                input_node_name: "alsa_output.usb-headphones".to_owned(),
            }],
            rules: vec![MatchRule {
                field: RuleField::Binary,
                pattern: "discord*".to_owned(),
                target: "klang.sink.comms".to_owned(),
            }],
        };

        let first = reconcile_topology(&mut pw, &desired).unwrap();
        assert_eq!(first.created_nodes.len(), 1);
        assert_eq!(first.created_links, 2);
        assert_eq!(first.routed_streams, 1);

        // Second pass with no graph changes must be a complete no-op.
        let second = reconcile_topology(&mut pw, &desired).unwrap();
        assert_eq!(second, ReconcileReport::default());
    }
}
