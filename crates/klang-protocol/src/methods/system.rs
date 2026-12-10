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
