//! RPC payloads for the `virtual.*` namespace.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::dsp::{DspEffectParams, DspSlot};
use crate::types::{Decibels, NodeId, Pan, VirtualNodeKind};

/// Metadata and live state of a Klang-managed virtual sink or source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VirtualNodeInfo {
    /// Stable logical Klang identifier (e.g. `"comms"`, `"stream-mic"`).
    pub id: String,
    /// Live PipeWire node ID when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    /// Human-readable display label.
    pub label: String,
    /// Virtual sink or virtual source.
    pub kind: VirtualNodeKind,
    /// Audio channel count (default `2`).
    pub channels: u16,
    /// Optional accent color token/hex for UI clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Mixer gain in dB.
    pub gain_db: Decibels,
    /// Stereo balance pan.
    pub pan: Pan,
    /// Mute flag.
    pub muted: bool,
    /// Solo flag.
    pub solo: bool,
    /// Mono sum flag.
    pub mono: bool,
    /// Per-destination send gains (`target_id -> gain_db`). Persisted and validated; currently
    /// linked at unity gain in RT DSP until multi-tap per-send gain staging is wired.
    #[serde(default)]
    pub sends: BTreeMap<String, Decibels>,
    /// Ordered inline DSP chain attached to this virtual node.
    #[serde(default)]
    pub dsp_chain: Vec<DspSlot>,
}

/// Parameters for `virtual.create`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CreateVirtualParams {
    /// Stable logical ID (lowercase slug, e.g. `"comms"`).
    pub id: String,
    /// Human-readable display label.
    pub label: String,
    /// Virtual sink or virtual source.
    pub kind: VirtualNodeKind,
    /// Channel count (defaults to `2` when omitted).
    #[serde(default = "default_stereo_channels")]
    pub channels: u16,
    /// Optional accent color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional initial inline DSP chain attached to the new virtual node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dsp: Vec<DspEffectParams>,
}

const fn default_stereo_channels() -> u16 {
    2
}

/// Parameters for `virtual.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateVirtualParams {
    /// Logical ID of the virtual node to update.
    pub id: String,
    /// Optional new label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional new accent color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional new display order index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
}

/// Parameters for `virtual.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeleteVirtualParams {
    /// Logical ID of the virtual node to destroy.
    pub id: String,
}
