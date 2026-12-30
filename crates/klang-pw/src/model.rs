//! PipeWire graph domain model (nodes, ports, links, virtual node specs, snapshots).

use std::collections::HashMap;
use std::fmt;

use crate::error::{PwError, Result};

/// Maximum supported audio channel count for virtual nodes and device FX (7.1 / 4-way stereo).
pub(crate) const MAX_CHANNELS: u16 = 8;

/// Standard PipeWire `audio.position` labels for 1..=8 channel nodes.
pub(crate) fn channel_labels(channels: u16) -> &'static [&'static str] {
    match channels {
        1 => &["MONO"],
        2 => &["FL", "FR"],
        3 => &["FL", "FR", "FC"],
        4 => &["FL", "FR", "RL", "RR"],
        5 => &["FL", "FR", "FC", "RL", "RR"],
        6 => &["FL", "FR", "FC", "LFE", "RL", "RR"],
        7 => &["FL", "FR", "FC", "LFE", "SL", "SR", "RC"],
        _ => &["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"],
    }
}

/// Canonical mono channel label list.
pub(crate) const MONO_CHANNELS: &[&str] = &["MONO"];

/// Canonical stereo channel label list.
pub(crate) const STEREO_CHANNELS: &[&str] = &["FL", "FR"];

/// PipeWire object ID for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// PipeWire object ID for a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortId(pub u32);

impl fmt::Display for PortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// PipeWire object ID for a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkId(pub u32);

impl fmt::Display for LinkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// PipeWire `media.class` classification relevant to audio routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaClass {
    /// Hardware playback sink (`Audio/Sink`).
    AudioSink,
    /// Hardware capture source (`Audio/Source`).
    AudioSource,
    /// Virtual sink (`Audio/Sink` created by Klang).
    VirtualSink,
    /// Virtual source (`Audio/Source/Virtual` created by Klang).
    VirtualSource,
    /// Application playback stream (`Stream/Output/Audio`).
    StreamOutputAudio,
    /// Application capture stream (`Stream/Input/Audio`).
    StreamInputAudio,
}

/// Signal direction of a PipeWire port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortDirection {
    /// Audio input port.
    Input,
    /// Audio output port.
    Output,
}

/// Kind of Klang-managed virtual node to create.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VirtualNodeKind {
    /// Virtual sink accepting application playback streams.
    Sink,
    /// Virtual source exposing processed audio to capture apps.
    Source,
}

impl VirtualNodeKind {
    /// Returns whether a node with `media_class` is a valid default for this kind.
    pub const fn matches_media_class(self, media_class: MediaClass) -> bool {
        match self {
            Self::Sink => matches!(media_class, MediaClass::AudioSink | MediaClass::VirtualSink),
            Self::Source => {
                matches!(
                    media_class,
                    MediaClass::AudioSource | MediaClass::VirtualSource
                )
            }
        }
    }
}

/// Specification for creating a Klang-managed virtual sink or source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualNodeSpec {
    /// Stable PipeWire `node.name` (e.g. `"klang.sink.comms"`).
    pub node_name: String,
    /// Human-readable `node.description` (e.g. `"Klang Comms"`).
    pub description: String,
    /// Virtual sink or virtual source.
    pub kind: VirtualNodeKind,
    /// Number of audio channels (`1` mono or `2` stereo).
    pub channels: u16,
}

impl VirtualNodeSpec {
    /// Validates that `node_name` is non-empty and `channels` is in `1..=8`.
    ///
    /// # Errors
    /// Returns [`PwError::InvalidSpec`] if the specification is invalid.
    pub fn validate(&self) -> Result<()> {
        if self.node_name.trim().is_empty() {
            return Err(PwError::InvalidSpec(
                "node_name must not be empty".to_owned(),
            ));
        }
        if self.channels == 0 || self.channels > MAX_CHANNELS {
            return Err(PwError::InvalidSpec(format!(
                "unsupported channel count {}; expected 1..={MAX_CHANNELS}",
                self.channels
            )));
        }
        Ok(())
    }
}

/// Validates that an optional gain value in dB is finite.
pub(crate) fn validate_gain_db(gain_db: Option<f32>) -> Result<()> {
    if let Some(db) = gain_db
        && !db.is_finite()
    {
        return Err(PwError::InvalidSpec("gain_db must be finite".to_owned()));
    }
    Ok(())
}

/// A PipeWire audio port belonging to a [`PwNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PwPort {
    /// Live PipeWire port ID.
    pub id: PortId,
    /// Owning node ID.
    pub node_id: NodeId,
    /// Port name (e.g. `"playback_FL"`, `"monitor_FL"`).
    pub name: String,
    /// Port direction.
    pub direction: PortDirection,
    /// Canonical channel label (`"FL"`, `"FR"`, `"MONO"`, etc.), if known.
    pub channel: Option<String>,
}

/// A PipeWire node in the live audio graph.
#[derive(Debug, Clone, PartialEq)]
pub struct PwNode {
    /// Live PipeWire node ID.
    pub id: NodeId,
    /// Stable `node.name`.
    pub name: String,
    /// Human-readable description or nick.
    pub description: String,
    /// Audio media class.
    pub media_class: MediaClass,
    /// Whether this node carries `klang.managed = "true"`.
    pub klang_managed: bool,
    /// Whether `node.passive = "true"` is set (suspends when idle).
    pub passive: bool,
    /// Application display name (`application.name`) for stream nodes.
    pub application_name: Option<String>,
    /// Per-stream media name (`media.name`) for stream nodes.
    pub media_name: Option<String>,
    /// Application binary (`application.process.binary`) for stream nodes.
    pub binary: Option<String>,
    /// Media role (`media.role`) for stream nodes.
    pub media_role: Option<String>,
    /// OS process ID (`application.process.id`) for stream nodes.
    pub pid: Option<u32>,
    /// Desktop icon name (`application.icon-name`) for stream nodes.
    pub icon_name: Option<String>,
    /// WirePlumber-compatible `target.object` metadata assigned to this stream, if any.
    pub target_object: Option<String>,
    /// Stable hardware serial (`device.serial`) when reported by PipeWire.
    pub device_serial: Option<String>,
    /// Bluetooth MAC address (`api.bluez5.address`) when reported by PipeWire.
    pub bluetooth_address: Option<String>,
    /// Declared channel count (`audio.channels`) reported by PipeWire, if any.
    pub audio_channels: Option<u16>,
    /// Current node gain in dB.
    pub gain_db: f32,
    /// Current mute flag.
    pub muted: bool,
}

/// An active PipeWire port-to-port link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PwLink {
    /// Live PipeWire link ID.
    pub id: LinkId,
    /// Source (output) node ID.
    pub output_node: NodeId,
    /// Source (output) port ID.
    pub output_port: PortId,
    /// Destination (input) node ID.
    pub input_node: NodeId,
    /// Destination (input) port ID.
    pub input_port: PortId,
}

/// One selectable profile on a PipeWire audio hardware device (`SPA_PARAM_EnumProfile` / `SPA_PARAM_Profile`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PwCardProfile {
    /// PipeWire profile index passed to `SPA_PARAM_Profile`.
    pub index: u32,
    /// Stable profile name (e.g. `"output:analog-stereo"`, `"pro-audio"`, `"off"`).
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// Whether PipeWire reports the profile as available (`SPA_PARAM_AVAILABILITY_yes` or unknown).
    pub available: bool,
}

/// PipeWire audio hardware device (`ObjectType::Device` with `media.class = Audio/Device`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PwDevice {
    /// PipeWire global object ID of the device.
    pub id: NodeId,
    /// Stable `device.name` (e.g. `"alsa_card.pci-0000_00_1f.3"`).
    pub name: String,
    /// Human-readable `device.description` or `device.nick`.
    pub description: String,
    /// Currently active profile index, if reported.
    pub active_profile_index: Option<u32>,
    /// Enumerated selectable card profiles.
    pub profiles: Vec<PwCardProfile>,
}

/// Point-in-time snapshot of the PipeWire audio graph.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphSnapshot {
    /// Active PipeWire graph sample rate in Hz (e.g. `48_000`).
    pub sample_rate: u32,
    /// Active PipeWire quantum in frames (e.g. `256`).
    pub quantum: u32,
    /// Current default playback sink, if known.
    pub default_sink: Option<NodeId>,
    /// Current default capture source, if known.
    pub default_source: Option<NodeId>,
    /// All discovered audio nodes.
    pub nodes: Vec<PwNode>,
    /// All discovered audio ports.
    pub ports: Vec<PwPort>,
    /// All active audio links.
    pub links: Vec<PwLink>,
    /// All discovered PipeWire audio hardware devices (cards) and their profiles.
    pub devices: Vec<PwDevice>,
}

/// Precomputed lookup maps over a [`GraphSnapshot`] for repeated reconciliation queries.
///
/// Building this index once per snapshot replaces nested linear scans (by node ID, node name,
/// port ID, and node-to-node link pair) while the snapshot is read.
#[derive(Debug, Clone)]
pub struct GraphIndex<'a> {
    nodes: &'a [PwNode],
    nodes_by_id: HashMap<NodeId, &'a PwNode>,
    nodes_by_name: HashMap<&'a str, &'a PwNode>,
    ports_by_id: HashMap<PortId, &'a PwPort>,
    ports_by_node: HashMap<NodeId, NodePorts<'a>>,
    links_by_nodes: HashMap<(NodeId, NodeId), Vec<&'a PwLink>>,
}

#[derive(Debug, Clone, Default)]
struct NodePorts<'a> {
    inputs: Vec<&'a PwPort>,
    outputs: Vec<&'a PwPort>,
}

impl<'a> GraphIndex<'a> {
    /// Returns all nodes in snapshot order.
    pub fn nodes(&self) -> &'a [PwNode] {
        self.nodes
    }

    /// Looks up a node by its [`NodeId`].
    pub fn node(&self, id: NodeId) -> Option<&'a PwNode> {
        self.nodes_by_id.get(&id).copied()
    }

    /// Looks up a node by its stable `node.name` (first matching node in snapshot order).
    pub fn node_by_name(&self, name: &str) -> Option<&'a PwNode> {
        self.nodes_by_name.get(name).copied()
    }

    /// Looks up a port by its [`PortId`].
    pub fn port(&self, id: PortId) -> Option<&'a PwPort> {
        self.ports_by_id.get(&id).copied()
    }

    /// Returns all ports of `node_id` with the given direction, in snapshot order.
    pub fn ports(&self, node_id: NodeId, direction: PortDirection) -> &[&'a PwPort] {
        self.ports_by_node
            .get(&node_id)
            .map_or(&[], |ports| match direction {
                PortDirection::Input => ports.inputs.as_slice(),
                PortDirection::Output => ports.outputs.as_slice(),
            })
    }

    /// Returns all links between `output_node` and `input_node`, in snapshot order.
    pub fn links_between(&self, output_node: NodeId, input_node: NodeId) -> &[&'a PwLink] {
        self.links_by_nodes
            .get(&(output_node, input_node))
            .map_or(&[], Vec::as_slice)
    }

    /// Returns whether an exact port-to-port link exists between the two nodes.
    pub fn has_link(
        &self,
        output_node: NodeId,
        output_port: PortId,
        input_node: NodeId,
        input_port: PortId,
    ) -> bool {
        self.links_between(output_node, input_node)
            .iter()
            .any(|link| link.output_port == output_port && link.input_port == input_port)
    }

    /// Computes channel-matched `(output_port, input_port)` pairs between two nodes using the
    /// precomputed port lookup, with mono-to-stereo fan-out when the source has 1 output port.
    pub fn match_port_pairs(
        &self,
        output_node: NodeId,
        input_node: NodeId,
    ) -> Vec<(PortId, PortId)> {
        let outs = self.ports(output_node, PortDirection::Output);
        let ins = self.ports(input_node, PortDirection::Input);

        if outs.is_empty() || ins.is_empty() {
            return Vec::new();
        }

        if let [only_out] = outs
            && ins.len() == 2
        {
            return ins.iter().map(|i| (only_out.id, i.id)).collect();
        }

        let mut pairs = Vec::new();
        for out_port in outs {
            if let Some(ch) = &out_port.channel
                && let Some(in_port) = ins
                    .iter()
                    .find(|i| i.channel.as_deref() == Some(ch.as_str()))
            {
                pairs.push((out_port.id, in_port.id));
            }
        }
        let matched_outs: Vec<PortId> = pairs.iter().map(|(out, _)| *out).collect();
        let matched_ins: Vec<PortId> = pairs.iter().map(|(_, input)| *input).collect();
        let unmatched_outs = outs.iter().filter(|out| !matched_outs.contains(&out.id));
        let unmatched_ins = ins.iter().filter(|input| !matched_ins.contains(&input.id));
        pairs.extend(
            unmatched_outs
                .zip(unmatched_ins)
                .map(|(out, input)| (out.id, input.id)),
        );
        pairs
    }
}

impl GraphSnapshot {
    /// Builds a [`GraphIndex`] for repeated lookups against this snapshot.
    pub fn index(&self) -> GraphIndex<'_> {
        let mut nodes_by_id = HashMap::with_capacity(self.nodes.len());
        let mut nodes_by_name = HashMap::with_capacity(self.nodes.len());
        for node in &self.nodes {
            nodes_by_id.insert(node.id, node);
            nodes_by_name.entry(node.name.as_str()).or_insert(node);
        }
        let mut ports_by_id = HashMap::with_capacity(self.ports.len());
        let mut ports_by_node: HashMap<NodeId, NodePorts<'_>> = HashMap::new();
        for port in &self.ports {
            ports_by_id.insert(port.id, port);
            let entry = ports_by_node.entry(port.node_id).or_default();
            match port.direction {
                PortDirection::Input => entry.inputs.push(port),
                PortDirection::Output => entry.outputs.push(port),
            }
        }
        let mut links_by_nodes: HashMap<(NodeId, NodeId), Vec<&PwLink>> = HashMap::new();
        for link in &self.links {
            links_by_nodes
                .entry((link.output_node, link.input_node))
                .or_default()
                .push(link);
        }
        GraphIndex {
            nodes: self.nodes.as_slice(),
            nodes_by_id,
            nodes_by_name,
            ports_by_id,
            ports_by_node,
            links_by_nodes,
        }
    }

    /// Returns the estimated buffer latency in milliseconds (`quantum / sample_rate * 1000`).
    pub fn latency_ms(&self) -> f32 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        let ms = (f64::from(self.quantum) / f64::from(self.sample_rate)) * 1000.0;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::as_conversions,
            reason = "audio latency in ms easily fits in f32 precision"
        )]
        {
            ms as f32
        }
    }

    /// Looks up a node by its [`NodeId`].
    pub fn node(&self, id: NodeId) -> Option<&PwNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Looks up a node by its stable `node.name`.
    pub fn node_by_name(&self, name: &str) -> Option<&PwNode> {
        self.nodes.iter().find(|n| n.name == name)
    }

    /// Removes `id` along with all ports and links referencing it, clearing default sink/source
    /// if they pointed to `id`.
    pub fn remove_node(&mut self, id: NodeId) {
        self.nodes.retain(|n| n.id != id);
        self.ports.retain(|p| p.node_id != id);
        self.links
            .retain(|l| l.output_node != id && l.input_node != id);
        if self.default_sink == Some(id) {
            self.default_sink = None;
        }
        if self.default_source == Some(id) {
            self.default_source = None;
        }
    }

    /// Validates explicit `(output_port, input_port)` pairs between `output_node` and `input_node`.
    pub(crate) fn validate_explicit_port_pairs(
        &self,
        output_node: NodeId,
        input_node: NodeId,
        pairs: &[(PortId, PortId)],
    ) -> Result<Vec<(PortId, PortId)>> {
        if self.node(output_node).is_none() {
            return Err(PwError::UnknownNode(output_node));
        }
        if self.node(input_node).is_none() {
            return Err(PwError::UnknownNode(input_node));
        }
        if pairs.is_empty() {
            return Err(PwError::IncompatiblePorts {
                output: output_node,
                input: input_node,
            });
        }
        let mut validated = Vec::with_capacity(pairs.len());
        for &(out_port, in_port) in pairs {
            let valid_out = self.ports.iter().any(|p| {
                p.id == out_port && p.node_id == output_node && p.direction == PortDirection::Output
            });
            let valid_in = self.ports.iter().any(|p| {
                p.id == in_port && p.node_id == input_node && p.direction == PortDirection::Input
            });
            if !valid_out || !valid_in {
                return Err(PwError::IncompatiblePorts {
                    output: output_node,
                    input: input_node,
                });
            }
            if !validated.contains(&(out_port, in_port)) {
                validated.push((out_port, in_port));
            }
        }
        Ok(validated)
    }

    /// Validates both endpoints exist and returns their matched `(output_port, input_port)` pairs.
    pub(crate) fn validated_link_pairs(
        &self,
        output_node: NodeId,
        input_node: NodeId,
    ) -> Result<Vec<(PortId, PortId)>> {
        if self.node(output_node).is_none() {
            return Err(PwError::UnknownNode(output_node));
        }
        if self.node(input_node).is_none() {
            return Err(PwError::UnknownNode(input_node));
        }
        let pairs = self.match_port_pairs(output_node, input_node);
        if pairs.is_empty() {
            return Err(PwError::IncompatiblePorts {
                output: output_node,
                input: input_node,
            });
        }
        Ok(pairs)
    }

    /// Validates that `node_id` exists and its media class is compatible with `kind`.
    pub(crate) fn validate_default_node(
        &self,
        kind: VirtualNodeKind,
        node_id: NodeId,
    ) -> Result<&PwNode> {
        let node = self.node(node_id).ok_or(PwError::UnknownNode(node_id))?;
        if !kind.matches_media_class(node.media_class) {
            return Err(PwError::InvalidSpec(format!(
                "node {node_id} with media class {:?} cannot be set as default {kind:?}",
                node.media_class
            )));
        }
        Ok(node)
    }

    /// Computes channel-matched `(output_port, input_port)` pairs between two nodes,
    /// with mono-to-stereo fan-out when the source has 1 output port.
    pub fn match_port_pairs(
        &self,
        output_node: NodeId,
        input_node: NodeId,
    ) -> Vec<(PortId, PortId)> {
        let outs: Vec<&PwPort> = self
            .ports
            .iter()
            .filter(|p| p.node_id == output_node && p.direction == PortDirection::Output)
            .collect();
        let ins: Vec<&PwPort> = self
            .ports
            .iter()
            .filter(|p| p.node_id == input_node && p.direction == PortDirection::Input)
            .collect();

        if outs.is_empty() || ins.is_empty() {
            return Vec::new();
        }

        if let [only_out] = outs.as_slice()
            && ins.len() == 2
        {
            return ins.iter().map(|i| (only_out.id, i.id)).collect();
        }

        let mut pairs = Vec::new();
        for out_port in &outs {
            if let Some(ch) = &out_port.channel
                && let Some(in_port) = ins
                    .iter()
                    .find(|i| i.channel.as_deref() == Some(ch.as_str()))
            {
                pairs.push((out_port.id, in_port.id));
            }
        }
        let matched_outs: Vec<PortId> = pairs.iter().map(|(out, _)| *out).collect();
        let matched_ins: Vec<PortId> = pairs.iter().map(|(_, input)| *input).collect();
        let unmatched_outs = outs.iter().filter(|out| !matched_outs.contains(&out.id));
        let unmatched_ins = ins.iter().filter(|input| !matched_ins.contains(&input.id));
        pairs.extend(
            unmatched_outs
                .zip(unmatched_ins)
                .map(|(out, input)| (out.id, input.id)),
        );
        pairs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_port_pairs_fills_unmatched_channels_positionally() {
        let out_node = NodeId(1);
        let in_node = NodeId(2);
        let snap = GraphSnapshot {
            sample_rate: 48_000,
            quantum: 256,
            default_sink: None,
            default_source: None,
            nodes: Vec::new(),
            ports: vec![
                PwPort {
                    id: PortId(10),
                    node_id: out_node,
                    name: "out_FL".to_owned(),
                    direction: PortDirection::Output,
                    channel: Some("FL".to_owned()),
                },
                PwPort {
                    id: PortId(11),
                    node_id: out_node,
                    name: "out_AUX1".to_owned(),
                    direction: PortDirection::Output,
                    channel: Some("AUX1".to_owned()),
                },
                PwPort {
                    id: PortId(20),
                    node_id: in_node,
                    name: "in_FL".to_owned(),
                    direction: PortDirection::Input,
                    channel: Some("FL".to_owned()),
                },
                PwPort {
                    id: PortId(21),
                    node_id: in_node,
                    name: "in_FR".to_owned(),
                    direction: PortDirection::Input,
                    channel: Some("FR".to_owned()),
                },
            ],
            links: Vec::new(),
            devices: Vec::new(),
        };

        let pairs = snap.match_port_pairs(out_node, in_node);
        assert_eq!(
            pairs,
            vec![(PortId(10), PortId(20)), (PortId(11), PortId(21))]
        );
        let index = snap.index();
        assert_eq!(index.match_port_pairs(out_node, in_node), pairs);
        assert!(index.port(PortId(10)).is_some());
        assert_eq!(index.ports(out_node, PortDirection::Output).len(), 2);
    }
}
