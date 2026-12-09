//! Client-facing graph view that folds each hidden DSP insert filter into its virtual node.
//!
//! A Klang virtual node is a WirePlumber-visible null-audio-sink adapter plus a hidden
//! `pw_filter` (see `filter`) wired in by channel:
//!
//! - sink: `apps -> sink -> sink monitor -> filter -> downstream`
//! - source: `upstream -> filter -> source input -> apps`
//!
//! The view presents the filter's outward-facing ports and links as the virtual node's own and
//! drops the internal hop, so callers see one node whose outputs (sink) or inputs (source)
//! carry processed audio. Port and link IDs stay real, so linking to a presented port or
//! destroying a presented link acts on the filter directly.

use std::collections::HashMap;

use crate::model::{GraphSnapshot, MediaClass, NodeId, PortDirection};

/// Virtual node ID to its hidden insert filter's node ID.
pub(super) type InsertMap = HashMap<NodeId, NodeId>;

/// The side of the virtual node that the filter replaces in the view.
fn facing(class: MediaClass) -> Option<PortDirection> {
    match class {
        MediaClass::VirtualSink => Some(PortDirection::Output),
        MediaClass::VirtualSource => Some(PortDirection::Input),
        MediaClass::AudioSink
        | MediaClass::AudioSource
        | MediaClass::StreamOutputAudio
        | MediaClass::StreamInputAudio => None,
    }
}

/// Rewrites `raw` so every insert filter appears as part of its virtual node.
pub(super) fn fold_inserts(raw: &GraphSnapshot, inserts: &InsertMap) -> GraphSnapshot {
    let mut view = raw.clone();
    for (&virtual_id, &filter_id) in inserts {
        let Some(side) = view.node(virtual_id).and_then(|n| facing(n.media_class)) else {
            continue;
        };
        // Without the filter's outward ports (still registering, or gone) keep the raw node.
        if !raw
            .ports
            .iter()
            .any(|p| p.node_id == filter_id && p.direction == side)
        {
            continue;
        }
        view.ports.retain(|p| {
            !(p.node_id == virtual_id && p.direction == side
                || p.node_id == filter_id && p.direction != side)
        });
        for port in &mut view.ports {
            if port.node_id == filter_id {
                port.node_id = virtual_id;
            }
        }
        view.links.retain(|l| match side {
            PortDirection::Output => l.input_node != filter_id,
            PortDirection::Input => l.output_node != filter_id,
        });
        for link in &mut view.links {
            if link.output_node == filter_id {
                link.output_node = virtual_id;
            }
            if link.input_node == filter_id {
                link.input_node = virtual_id;
            }
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LinkId, PortId, PwLink, PwNode, PwPort};

    fn node(id: u32, class: MediaClass) -> PwNode {
        PwNode {
            id: NodeId(id),
            name: format!("n{id}"),
            description: String::new(),
            media_class: class,
            klang_managed: true,
            passive: true,
            application_name: None,
            binary: None,
            media_role: None,
            target_object: None,
            gain_db: 0.0,
            muted: false,
        }
    }

    fn port(id: u32, node: u32, direction: PortDirection, ch: &str) -> PwPort {
        PwPort {
            id: PortId(id),
            node_id: NodeId(node),
            name: format!("p{id}"),
            direction,
            channel: Some(ch.to_owned()),
        }
    }

    fn link(id: u32, out: (u32, u32), input: (u32, u32)) -> PwLink {
        PwLink {
            id: LinkId(id),
            output_node: NodeId(out.0),
            output_port: PortId(out.1),
            input_node: NodeId(input.0),
            input_port: PortId(input.1),
        }
    }

    fn graph(nodes: Vec<PwNode>, ports: Vec<PwPort>, links: Vec<PwLink>) -> GraphSnapshot {
        GraphSnapshot {
            sample_rate: 48_000,
            quantum: 256,
            default_sink: None,
            default_source: None,
            nodes,
            ports,
            links,
        }
    }

    #[test]
    fn sink_insert_presents_filter_outputs_and_hides_internal_hop() {
        use PortDirection::{Input, Output};
        // Virtual sink 10 (ports 11 in, 12 monitor), filter 20 (21 in, 22 out), hardware 30.
        let raw = graph(
            vec![
                node(10, MediaClass::VirtualSink),
                node(30, MediaClass::AudioSink),
            ],
            vec![
                port(11, 10, Input, "MONO"),
                port(12, 10, Output, "MONO"),
                port(21, 20, Input, "MONO"),
                port(22, 20, Output, "MONO"),
                port(31, 30, Input, "MONO"),
            ],
            vec![link(1, (10, 12), (20, 21)), link(2, (20, 22), (30, 31))],
        );
        let view = fold_inserts(&raw, &InsertMap::from([(NodeId(10), NodeId(20))]));

        let mut ports: Vec<(u32, u32)> = view.ports.iter().map(|p| (p.id.0, p.node_id.0)).collect();
        ports.sort_unstable();
        assert_eq!(ports, vec![(11, 10), (22, 10), (31, 30)]);
        assert_eq!(view.links, vec![link(2, (10, 22), (30, 31))]);
        assert_eq!(
            view.match_port_pairs(NodeId(10), NodeId(30)),
            vec![(PortId(22), PortId(31))]
        );
    }

    #[test]
    fn source_insert_presents_filter_inputs() {
        use PortDirection::{Input, Output};
        // Mic 30 -> filter 20 -> virtual source 10.
        let raw = graph(
            vec![
                node(10, MediaClass::VirtualSource),
                node(30, MediaClass::AudioSource),
            ],
            vec![
                port(11, 10, Input, "MONO"),
                port(12, 10, Output, "MONO"),
                port(21, 20, Input, "MONO"),
                port(22, 20, Output, "MONO"),
                port(32, 30, Output, "MONO"),
            ],
            vec![link(1, (20, 22), (10, 11)), link(2, (30, 32), (20, 21))],
        );
        let view = fold_inserts(&raw, &InsertMap::from([(NodeId(10), NodeId(20))]));

        let mut ports: Vec<(u32, u32)> = view.ports.iter().map(|p| (p.id.0, p.node_id.0)).collect();
        ports.sort_unstable();
        assert_eq!(ports, vec![(12, 10), (21, 10), (32, 30)]);
        assert_eq!(view.links, vec![link(2, (30, 32), (10, 21))]);
    }

    #[test]
    fn insert_without_registered_ports_leaves_raw_node() {
        use PortDirection::{Input, Output};
        let raw = graph(
            vec![node(10, MediaClass::VirtualSink)],
            vec![port(11, 10, Input, "FL"), port(12, 10, Output, "FL")],
            Vec::new(),
        );
        let view = fold_inserts(&raw, &InsertMap::from([(NodeId(10), NodeId(20))]));
        assert_eq!(view, raw);
    }
}
