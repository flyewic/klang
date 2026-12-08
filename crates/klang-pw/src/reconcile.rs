//! Declarative PipeWire topology and WirePlumber-safe app-routing reconciliation.
//!
//! Run on daemon startup, profile load, or hardware hotplug to ensure every desired
//! Klang virtual node, desired node-to-node link, and auto-routing rule is applied
//! without duplicating existing links.

use std::collections::HashSet;

use crate::PipeWireBackend;
use crate::error::{PwError, Result};
use crate::model::{LinkId, MediaClass, NodeId, VirtualNodeKind, VirtualNodeSpec};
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
        let expected_class = match spec.kind {
            VirtualNodeKind::Sink => MediaClass::VirtualSink,
            VirtualNodeKind::Source => MediaClass::VirtualSource,
        };
        match snap.node_by_name(&spec.node_name) {
            Some(existing) if existing.klang_managed && existing.media_class == expected_class => {}
            Some(existing) => {
                return Err(PwError::InvalidSpec(format!(
                    "existing node {:?} (managed={}, class={:?}) conflicts with desired virtual {:?}",
                    spec.node_name, existing.klang_managed, existing.media_class, spec.kind
                )));
            }
            None => {
                let id = backend.create_virtual_node(spec)?;
                report.created_nodes.push(id);
            }
        }
    }

    if !report.created_nodes.is_empty() {
        snap = backend.snapshot()?;
    }

    // 2. Ensure desired node-to-node links exist when both endpoints are present.
    let existing_link_ids: HashSet<LinkId> = snap.links.iter().map(|l| l.id).collect();
    let mut processed_pairs: HashSet<(NodeId, NodeId)> = HashSet::new();
    for link in &desired.links {
        let Some(out_id) = snap.node_by_name(&link.output_node_name).map(|n| n.id) else {
            continue;
        };
        let Some(in_id) = snap.node_by_name(&link.input_node_name).map(|n| n.id) else {
            continue;
        };
        if !processed_pairs.insert((out_id, in_id)) {
            continue;
        }
        let expected_pairs = snap.match_port_pairs(out_id, in_id);
        let all_linked = !expected_pairs.is_empty()
            && expected_pairs.iter().all(|&(out_port, in_port)| {
                snap.links
                    .iter()
                    .any(|l| l.output_port == out_port && l.input_port == in_port)
            });
        if !all_linked {
            let created = backend.link_nodes(out_id, in_id)?;
            report.created_links += created
                .into_iter()
                .filter(|id| !existing_link_ids.contains(id))
                .count();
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
        if let Some(raw_target) = match_stream_to_target(node, &desired.rules) {
            let resolved_target = raw_target
                .parse::<u32>()
                .ok()
                .and_then(|raw_id| snap.node(NodeId(raw_id)))
                .map_or(raw_target, |target_node| target_node.name.as_str());
            if node.target_object.as_deref() != Some(resolved_target) {
                backend.set_stream_target_object(node.id, Some(resolved_target))?;
                report.routed_streams += 1;
            }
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

    #[test]
    fn reconcile_deduplicates_links_and_restores_missing_channel() {
        let mut pw = MockPipeWire::seeded_desktop();
        let desired = DesiredTopology {
            virtual_nodes: vec![VirtualNodeSpec {
                node_name: "klang.sink.comms".to_owned(),
                description: "Klang Comms".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
            }],
            links: vec![
                DesiredLink {
                    output_node_name: "klang.sink.comms".to_owned(),
                    input_node_name: "alsa_output.usb-headphones".to_owned(),
                },
                DesiredLink {
                    output_node_name: "klang.sink.comms".to_owned(),
                    input_node_name: "alsa_output.usb-headphones".to_owned(),
                },
            ],
            rules: Vec::new(),
        };

        let first = reconcile_topology(&mut pw, &desired).unwrap();
        assert_eq!(first.created_links, 2);

        // Destroy one of the two stereo channel links and ensure reconciliation restores it.
        let snap = pw.snapshot().unwrap();
        let comms_id = snap.node_by_name("klang.sink.comms").unwrap().id;
        let hp_id = snap.node_by_name("alsa_output.usb-headphones").unwrap().id;
        let one_link = snap
            .links
            .iter()
            .find(|l| l.output_node == comms_id && l.input_node == hp_id)
            .unwrap()
            .id;
        pw.destroy_link(one_link).unwrap();

        let repaired = reconcile_topology(&mut pw, &desired).unwrap();
        assert_eq!(repaired.created_links, 1);

        let after = pw.snapshot().unwrap();
        let link_count = after
            .links
            .iter()
            .filter(|l| l.output_node == comms_id && l.input_node == hp_id)
            .count();
        assert_eq!(link_count, 2);
    }

    #[test]
    fn reconcile_resolves_numeric_hardware_id_rule_target_to_node_name() {
        let mut pw = MockPipeWire::seeded_desktop();
        let snap = pw.snapshot().unwrap();
        let speakers = snap.node_by_name("alsa_output.pci-speakers").unwrap();
        let speakers_id_str = speakers.id.to_string();

        let desired = DesiredTopology {
            virtual_nodes: Vec::new(),
            links: Vec::new(),
            rules: vec![MatchRule {
                field: RuleField::Binary,
                pattern: "spotify".to_owned(),
                target: speakers_id_str,
            }],
        };

        let first = reconcile_topology(&mut pw, &desired).unwrap();
        assert_eq!(first.routed_streams, 1);

        let after = pw.snapshot().unwrap();
        let spotify = after
            .nodes
            .iter()
            .find(|n| n.binary.as_deref() == Some("spotify"))
            .unwrap();
        assert_eq!(
            spotify.target_object.as_deref(),
            Some("alsa_output.pci-speakers")
        );

        let second = reconcile_topology(&mut pw, &desired).unwrap();
        assert_eq!(second, ReconcileReport::default());
    }

    #[test]
    fn reconcile_rejects_unmanaged_or_mismatched_same_name_node() {
        let mut pw = MockPipeWire::seeded_desktop();
        // Unmanaged hardware sink with the same name as a desired virtual sink.
        let conflict_unmanaged = DesiredTopology {
            virtual_nodes: vec![VirtualNodeSpec {
                node_name: "alsa_output.usb-headphones".to_owned(),
                description: "Conflicting Sink".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
            }],
            links: Vec::new(),
            rules: Vec::new(),
        };
        assert!(matches!(
            reconcile_topology(&mut pw, &conflict_unmanaged),
            Err(PwError::InvalidSpec(_))
        ));

        // Managed virtual sink requested as a virtual source.
        pw.create_virtual_node(&VirtualNodeSpec {
            node_name: "klang.sink.comms".to_owned(),
            description: "Klang Comms".to_owned(),
            kind: VirtualNodeKind::Sink,
            channels: 2,
        })
        .unwrap();
        let conflict_class = DesiredTopology {
            virtual_nodes: vec![VirtualNodeSpec {
                node_name: "klang.sink.comms".to_owned(),
                description: "Wrong Kind".to_owned(),
                kind: VirtualNodeKind::Source,
                channels: 2,
            }],
            links: Vec::new(),
            rules: Vec::new(),
        };
        assert!(matches!(
            reconcile_topology(&mut pw, &conflict_class),
            Err(PwError::InvalidSpec(_))
        ));
    }
}
