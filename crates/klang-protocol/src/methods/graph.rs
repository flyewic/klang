//! RPC payloads for the `graph.*` namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::methods::dsp::DspSlot;
use crate::types::{
    Decibels, LinkId, NodeId, NodeKind, PortDirection, PortId, ToggleAction, VirtualNodeKind,
};

/// Summary of a PipeWire node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeInfo {
    /// Live PipeWire node ID.
    pub id: NodeId,
    /// Stable PipeWire `node.name`.
    pub name: String,
    /// Human-readable label (`node.description` or `node.nick`).
    pub label: String,
    /// High-level node kind.
    pub kind: NodeKind,
    /// Whether this node is created and managed by `klangd`.
    pub klang_managed: bool,
    /// Current volume/gain in dB.
    pub gain_db: Decibels,
    /// Current mute state.
    pub muted: bool,
    /// Number of audio channels (e.g. `1` mono, `2` stereo).
    pub channels: u16,
    /// Inline DSP chain on a hardware sink or source (device FX). Always empty for other
    /// nodes; a virtual node's chain lives on its `VirtualNodeInfo`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dsp_chain: Vec<DspSlot>,
}

/// Summary of a PipeWire port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PortInfo {
    /// Live PipeWire port ID.
    pub id: PortId,
    /// Owning node ID.
    pub node_id: NodeId,
    /// Port name (e.g. `"playback_FL"`).
    pub name: String,
    /// Signal direction.
    pub direction: PortDirection,
    /// Optional audio channel position (e.g. `"FL"`, `"FR"`, `"MONO"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

/// Summary of an active PipeWire link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkInfo {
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

/// Parameters for `graph.list_nodes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListNodesParams {
    /// Optional filter by node kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<NodeKind>,
    /// Optional filter restricting to Klang-managed nodes only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub klang_managed_only: Option<bool>,
}

/// Parameters for `graph.list_ports`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListPortsParams {
    /// Optional filter to list ports belonging to a single node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
}

/// Explicit port-to-port pair for `graph.link`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PortPair {
    /// Output port ID.
    pub output_port: PortId,
    /// Input port ID.
    pub input_port: PortId,
}

/// Parameters for `graph.link`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkParams {
    /// Source (output) node ID.
    pub output_node: NodeId,
    /// Destination (input) node ID.
    pub input_node: NodeId,
    /// Optional explicit port pairs; when empty, channel-matched ports are linked automatically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub port_pairs: Vec<PortPair>,
}

/// Parameters for `graph.unlink`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum UnlinkParams {
    /// Destroy a single link by its [`LinkId`].
    ById {
        /// Link ID to destroy.
        link_id: LinkId,
    },
    /// Remove all links between `output_node` and `input_node`.
    ByNodes {
        /// Output node ID.
        output_node: NodeId,
        /// Input node ID.
        input_node: NodeId,
    },
}

/// Parameters for `graph.set_default`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetDefaultParams {
    /// Whether to set the default sink or default source.
    pub kind: VirtualNodeKind,
    /// Target node ID.
    pub node_id: NodeId,
}

/// Parameters for `graph.set_node_volume`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetNodeVolumeParams {
    /// Target PipeWire node ID.
    pub node_id: NodeId,
    /// Optional new gain in dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<Decibels>,
    /// Optional mute action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<ToggleAction>,
}
