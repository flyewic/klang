//! Typed RPC request parameters, response payloads, and snapshot models for all protocol namespaces.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{
    ClientSource, Decibels, EventTopic, LinkId, NodeId, NodeKind, Pan, PortDirection, PortId,
    Revision, RuleMatchField, ToggleAction, VirtualNodeKind,
};

// ---------------------------------------------------------------------------
// 1. system.*
// ---------------------------------------------------------------------------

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
}

// ---------------------------------------------------------------------------
// 2. graph.*
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// 3. virtual.*
// ---------------------------------------------------------------------------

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
    /// Per-destination send gains (`target_id -> gain_db`).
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

// ---------------------------------------------------------------------------
// 4. route.*
// ---------------------------------------------------------------------------

/// Active application audio stream discovered in PipeWire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppStreamInfo {
    /// Live PipeWire stream node ID.
    pub node_id: NodeId,
    /// Application display name (`application.name`).
    pub app_name: String,
    /// Executable binary name (`application.process.binary`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// PipeWire `media.role`, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_role: Option<String>,
    /// Current target sink/source node ID, if linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<NodeId>,
    /// Current target Klang virtual node logical ID, if routed to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_virtual_id: Option<String>,
}

/// Parameters for `route.assign_app`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AssignAppParams {
    /// Application stream node ID.
    pub app_node_id: NodeId,
    /// Target sink/source node ID or Klang virtual node logical ID.
    pub target: String,
    /// When `true`, also save a persistent auto-routing rule for this app.
    #[serde(default)]
    pub remember: bool,
}

/// Persistent app auto-routing rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RoutingRule {
    /// Unique rule identifier.
    pub id: String,
    /// Stream metadata field to match against.
    pub match_field: RuleMatchField,
    /// Case-insensitive glob or exact pattern.
    pub pattern: String,
    /// Target virtual or hardware node identifier.
    pub target: String,
}

/// Parameters for `route.rules.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddRuleParams {
    /// Stream metadata field to match against.
    pub match_field: RuleMatchField,
    /// Case-insensitive glob or exact pattern.
    pub pattern: String,
    /// Target virtual or hardware node identifier.
    pub target: String,
}

/// Parameters for `route.rules.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveRuleParams {
    /// Rule identifier to remove.
    pub id: String,
}

// ---------------------------------------------------------------------------
// 5. mixer.*
// ---------------------------------------------------------------------------

/// Parameters for `mixer.set_gain`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetGainParams {
    /// Target virtual node logical ID or PipeWire node ID string.
    pub target: String,
    /// Desired gain in dB (subject to safety ceiling).
    pub gain_db: Decibels,
}

/// Parameters for `mixer.set_pan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetPanParams {
    /// Target virtual node logical ID.
    pub target: String,
    /// Stereo balance pan in `[-1.0, 1.0]`.
    pub pan: Pan,
}

/// Parameters for `mixer.set_mute`, `mixer.set_solo`, and `mixer.set_mono`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToggleTargetParams {
    /// Target virtual node logical ID or PipeWire node ID string.
    pub target: String,
    /// Enable, disable, or toggle state.
    pub action: ToggleAction,
}

/// Parameters for `mixer.set_send`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetSendParams {
    /// Source virtual node logical ID.
    pub source: String,
    /// Destination output/bus identifier.
    pub destination: String,
    /// Enable, disable, or toggle the send.
    pub action: ToggleAction,
    /// Optional send gain in dB (defaults to unity `0.0 dB` when enabling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<Decibels>,
}

// ---------------------------------------------------------------------------
// 6. dsp.*
// ---------------------------------------------------------------------------

/// Biquad filter shape for Parametric EQ bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EqFilterKind {
    /// Peaking EQ (`PK`).
    Peaking,
    /// Low-shelf (`LSC`).
    LowShelf,
    /// High-shelf (`HSC`).
    HighShelf,
    /// Low-pass (`LP`).
    LowPass,
    /// High-pass (`HP`).
    HighPass,
    /// Band-pass (`BP`).
    BandPass,
    /// Notch (`NO`).
    Notch,
}

/// Single band in a Parametric EQ chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EqBand {
    /// Whether this band is active.
    pub enabled: bool,
    /// Biquad filter shape.
    pub kind: EqFilterKind,
    /// Center or corner frequency in Hz.
    pub freq_hz: f32,
    /// Band gain in dB (unused for HP/LP/BP/Notch).
    pub gain_db: Decibels,
    /// Quality factor (`Q`).
    pub q: f32,
}

/// Built-in inline DSP effect configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DspEffectParams {
    /// AutoEQ-compatible N-band Parametric EQ.
    ParametricEq {
        /// Global preamp trim in dB.
        preamp_db: Decibels,
        /// Ordered filter bands.
        bands: Vec<EqBand>,
    },
    /// Speech noise suppression (RNNoise).
    NoiseSuppression {
        /// Voice activity threshold (`0.0..=1.0`).
        vad_threshold: f32,
        /// Wet/dry mix (`0.0..=1.0`).
        mix: f32,
    },
    /// Noise gate / downward expander.
    NoiseGate {
        /// Gate threshold in dB.
        threshold_db: Decibels,
        /// Expansion ratio (`1.0..=20.0`).
        ratio: f32,
        /// Attack time in ms.
        attack_ms: f32,
        /// Hold time in ms.
        hold_ms: f32,
        /// Release time in ms.
        release_ms: f32,
    },
    /// Dynamic range compressor.
    Compressor {
        /// Compression threshold in dB.
        threshold_db: Decibels,
        /// Compression ratio (`1.0..=20.0`).
        ratio: f32,
        /// Soft knee width in dB.
        knee_db: f32,
        /// Attack time in ms.
        attack_ms: f32,
        /// Release time in ms.
        release_ms: f32,
        /// Makeup gain in dB.
        makeup_db: Decibels,
    },
    /// Brickwall output limiter.
    Limiter {
        /// Output ceiling in dBFS.
        ceiling_db: Decibels,
        /// Release time in ms.
        release_ms: f32,
    },
    /// Split-band vocal de-esser.
    DeEsser {
        /// Sibilance detector center frequency in Hz.
        freq_hz: f32,
        /// Detection threshold in dBFS.
        threshold_db: Decibels,
        /// Attenuation ratio (`1.0..=12.0`).
        ratio: f32,
        /// Maximum attenuation depth in dB.
        max_reduction_db: f32,
    },
}

/// One effect slot in a node's ordered inline DSP chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DspSlot {
    /// Stable slot identifier within the node's chain.
    pub slot_id: String,
    /// Whether this effect is bypassed.
    pub bypassed: bool,
    /// Effect parameters.
    pub effect: DspEffectParams,
}

/// Parameters for `dsp.get_chain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TargetNodeParams {
    /// Klang virtual node logical ID.
    pub target: String,
}

/// Parameters for `dsp.add_effect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AddEffectParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Effect parameters to append or insert.
    pub effect: DspEffectParams,
    /// Optional zero-based insertion index (appends to end when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
}

/// Parameters for `dsp.update_effect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateEffectParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Effect slot ID to update.
    pub slot_id: String,
    /// Replacement effect parameters.
    pub effect: DspEffectParams,
}

/// Parameters for `dsp.set_bypass`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetBypassParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Optional slot ID; when `None`, toggles bypass for the entire node chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    /// Enable, disable, or toggle bypass.
    pub action: ToggleAction,
}

/// Parameters for `dsp.reorder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReorderEffectsParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Desired ordered list of existing `slot_id`s.
    pub slot_ids: Vec<String>,
}

/// Parameters for `dsp.remove_effect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveEffectParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Effect slot ID to remove.
    pub slot_id: String,
}

/// Parameters for `dsp.import_autoeq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportAutoEqParams {
    /// Klang virtual node logical ID.
    pub target: String,
    /// Raw EqualizerAPO / AutoEQ `.txt` file contents.
    pub contents: String,
}

/// Parameters for `dsp.presets.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListPresetsParams {
    /// Optional effect type filter (e.g. `"parametric_eq"`, `"compressor"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
}

/// Parameters for `dsp.presets.load`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoadPresetParams {
    /// Target Klang virtual node logical ID.
    pub target: String,
    /// Effect type identifier (e.g. `"parametric_eq"`, `"compressor"`).
    pub effect: String,
    /// Preset name (stem of `<name>.toml`).
    pub name: String,
}

/// Parameters for `dsp.presets.save`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SavePresetParams {
    /// Effect type identifier (e.g. `"parametric_eq"`).
    pub effect: String,
    /// Preset name to save.
    pub name: String,
    /// Effect parameters to persist.
    pub params: DspEffectParams,
}

// ---------------------------------------------------------------------------
// 7. profile.*
// ---------------------------------------------------------------------------

/// Summary of a saved topology profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileSummary {
    /// Profile name (stem of `<name>.toml`).
    pub name: String,
    /// Whether this profile is currently active.
    pub active: bool,
}

/// Parameters for `profile.load`, `profile.save`, and `profile.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileNameParams {
    /// Profile name.
    pub name: String,
}

// ---------------------------------------------------------------------------
// 8. history.*
// ---------------------------------------------------------------------------

/// One operation inside a `history.batch` atomic transaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchOperation {
    /// RPC method name (e.g. `"mixer.set_gain"`, `"dsp.add_effect"`).
    pub method: String,
    /// Method parameters object.
    #[serde(default)]
    pub params: Value,
}

/// Parameters for `history.batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Human-readable transaction label stored in undo history.
    pub label: String,
    /// Optional optimistic concurrency guard; fails with `REVISION_CONFLICT` if mismatched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Revision>,
    /// Ordered list of mutating operations executed atomically.
    pub operations: Vec<BatchOperation>,
}

/// Parameters for `history.undo` and `history.redo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UndoRedoParams {
    /// Number of transactions to undo or redo (defaults to `1`).
    #[serde(default = "default_one")]
    pub count: usize,
}

const fn default_one() -> usize {
    1
}

/// Metadata for a single transaction in `klangd`'s undo/redo timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryEntry {
    /// Authoritative revision produced by this transaction.
    pub revision: Revision,
    /// Client that initiated this transaction.
    pub source: ClientSource,
    /// Human-readable transaction label.
    pub label: String,
    /// Unix timestamp in milliseconds when committed.
    pub timestamp_ms: u64,
}

// ---------------------------------------------------------------------------
// 9. events.*
// ---------------------------------------------------------------------------

/// Parameters for `events.subscribe` and `events.unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscribeParams {
    /// Topics to subscribe to or unsubscribe from.
    pub topics: Vec<EventTopic>,
}

/// Push delta payload delivered inside `events.notify` notifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventNotification {
    /// Authoritative revision after the change.
    pub revision: Revision,
    /// Event topic category.
    pub topic: EventTopic,
    /// Client that triggered this change.
    pub source: ClientSource,
    /// Structured delta payload specific to `topic`.
    pub payload: Value,
}

// ---------------------------------------------------------------------------
// Canonical RPC method names
// ---------------------------------------------------------------------------

/// Canonical JSON-RPC method names exposed by `klangd`.
pub mod method {
    /// `system.hello`
    pub const SYSTEM_HELLO: &str = "system.hello";
    /// `system.status`
    pub const SYSTEM_STATUS: &str = "system.status";
    /// `system.schema`
    pub const SYSTEM_SCHEMA: &str = "system.schema";
    /// `system.snapshot`
    pub const SYSTEM_SNAPSHOT: &str = "system.snapshot";

    /// `graph.list_nodes`
    pub const GRAPH_LIST_NODES: &str = "graph.list_nodes";
    /// `graph.list_ports`
    pub const GRAPH_LIST_PORTS: &str = "graph.list_ports";
    /// `graph.list_links`
    pub const GRAPH_LIST_LINKS: &str = "graph.list_links";
    /// `graph.link`
    pub const GRAPH_LINK: &str = "graph.link";
    /// `graph.unlink`
    pub const GRAPH_UNLINK: &str = "graph.unlink";
    /// `graph.set_default`
    pub const GRAPH_SET_DEFAULT: &str = "graph.set_default";
    /// `graph.set_node_volume`
    pub const GRAPH_SET_NODE_VOLUME: &str = "graph.set_node_volume";

    /// `virtual.create`
    pub const VIRTUAL_CREATE: &str = "virtual.create";
    /// `virtual.update`
    pub const VIRTUAL_UPDATE: &str = "virtual.update";
    /// `virtual.delete`
    pub const VIRTUAL_DELETE: &str = "virtual.delete";
    /// `virtual.list`
    pub const VIRTUAL_LIST: &str = "virtual.list";

    /// `route.list_apps`
    pub const ROUTE_LIST_APPS: &str = "route.list_apps";
    /// `route.assign_app`
    pub const ROUTE_ASSIGN_APP: &str = "route.assign_app";
    /// `route.rules.list`
    pub const ROUTE_RULES_LIST: &str = "route.rules.list";
    /// `route.rules.add`
    pub const ROUTE_RULES_ADD: &str = "route.rules.add";
    /// `route.rules.remove`
    pub const ROUTE_RULES_REMOVE: &str = "route.rules.remove";

    /// `mixer.set_gain`
    pub const MIXER_SET_GAIN: &str = "mixer.set_gain";
    /// `mixer.set_pan`
    pub const MIXER_SET_PAN: &str = "mixer.set_pan";
    /// `mixer.set_mute`
    pub const MIXER_SET_MUTE: &str = "mixer.set_mute";
    /// `mixer.set_solo`
    pub const MIXER_SET_SOLO: &str = "mixer.set_solo";
    /// `mixer.set_mono`
    pub const MIXER_SET_MONO: &str = "mixer.set_mono";
    /// `mixer.set_send`
    pub const MIXER_SET_SEND: &str = "mixer.set_send";

    /// `dsp.get_chain`
    pub const DSP_GET_CHAIN: &str = "dsp.get_chain";
    /// `dsp.add_effect`
    pub const DSP_ADD_EFFECT: &str = "dsp.add_effect";
    /// `dsp.update_effect`
    pub const DSP_UPDATE_EFFECT: &str = "dsp.update_effect";
    /// `dsp.set_bypass`
    pub const DSP_SET_BYPASS: &str = "dsp.set_bypass";
    /// `dsp.reorder`
    pub const DSP_REORDER: &str = "dsp.reorder";
    /// `dsp.remove_effect`
    pub const DSP_REMOVE_EFFECT: &str = "dsp.remove_effect";
    /// `dsp.import_autoeq`
    pub const DSP_IMPORT_AUTOEQ: &str = "dsp.import_autoeq";
    /// `dsp.export_autoeq`
    pub const DSP_EXPORT_AUTOEQ: &str = "dsp.export_autoeq";
    /// `dsp.presets.list`
    pub const DSP_PRESETS_LIST: &str = "dsp.presets.list";
    /// `dsp.presets.load`
    pub const DSP_PRESETS_LOAD: &str = "dsp.presets.load";
    /// `dsp.presets.save`
    pub const DSP_PRESETS_SAVE: &str = "dsp.presets.save";

    /// `profile.list`
    pub const PROFILE_LIST: &str = "profile.list";
    /// `profile.load`
    pub const PROFILE_LOAD: &str = "profile.load";
    /// `profile.save`
    pub const PROFILE_SAVE: &str = "profile.save";
    /// `profile.delete`
    pub const PROFILE_DELETE: &str = "profile.delete";

    /// `history.batch`
    pub const HISTORY_BATCH: &str = "history.batch";
    /// `history.undo`
    pub const HISTORY_UNDO: &str = "history.undo";
    /// `history.redo`
    pub const HISTORY_REDO: &str = "history.redo";
    /// `history.list`
    pub const HISTORY_LIST: &str = "history.list";

    /// `events.subscribe`
    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
    /// `events.unsubscribe`
    pub const EVENTS_UNSUBSCRIBE: &str = "events.unsubscribe";
    /// `events.notify` (server → client notification)
    pub const EVENTS_NOTIFY: &str = "events.notify";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_roundtrip_matches_protocol_spec() {
        let params = HelloParams {
            protocol: crate::PROTOCOL_VERSION.to_owned(),
            client: "klang-cli".to_owned(),
            source: ClientSource::Cli,
        };
        let json = serde_json::to_string(&params).unwrap();
        let decoded: HelloParams = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, params);

        let result = HelloResult {
            protocol: crate::PROTOCOL_VERSION.to_owned(),
            daemon_version: "0.1.0".to_owned(),
            revision: Revision(42),
            capabilities: vec!["pipewire.live".to_owned(), "dsp.inline".to_owned()],
        };
        let decoded_res: HelloResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(decoded_res, result);
    }

    #[test]
    fn dsp_effect_and_batch_roundtrip() {
        let eq = DspEffectParams::ParametricEq {
            preamp_db: Decibels::new(-1.5).unwrap(),
            bands: vec![EqBand {
                enabled: true,
                kind: EqFilterKind::Peaking,
                freq_hz: 3200.0,
                gain_db: Decibels::new(2.5).unwrap(),
                q: 1.4,
            }],
        };
        let encoded = serde_json::to_string(&eq).unwrap();
        assert!(encoded.contains("\"type\":\"parametric_eq\""));
        let decoded: DspEffectParams = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, eq);

        let batch = BatchParams {
            label: "Agent: Boost presence on Mic".to_owned(),
            expected_revision: Some(Revision(7)),
            operations: vec![BatchOperation {
                method: method::DSP_ADD_EFFECT.to_owned(),
                params: serde_json::to_value(&AddEffectParams {
                    target: "mic".to_owned(),
                    effect: eq,
                    index: None,
                })
                .unwrap(),
            }],
        };
        let decoded_batch: BatchParams =
            serde_json::from_str(&serde_json::to_string(&batch).unwrap()).unwrap();
        assert_eq!(decoded_batch, batch);
    }

    #[test]
    fn unlink_params_supports_by_id_and_by_nodes() {
        let by_id = UnlinkParams::ById {
            link_id: LinkId(99),
        };
        let by_nodes = UnlinkParams::ByNodes {
            output_node: NodeId(10),
            input_node: NodeId(20),
        };
        assert_eq!(
            serde_json::from_str::<UnlinkParams>(&serde_json::to_string(&by_id).unwrap()).unwrap(),
            by_id
        );
        assert_eq!(
            serde_json::from_str::<UnlinkParams>(&serde_json::to_string(&by_nodes).unwrap())
                .unwrap(),
            by_nodes
        );
    }
}
