//! Wire protocol types for Klang (`control.sock` NDJSON JSON-RPC 2.0 + `telemetry.sock` binary frames).
//!
//! This crate is pure `std` (zero async runtime dependencies) so it can be shared cleanly
//! across `klangd`, `klang-engine`, `klang-client`, `klang` CLI/MCP, and third-party tools.

mod error;
mod jsonrpc;
pub mod methods;
mod types;

/// Current Klang wire protocol version string.
pub const PROTOCOL_VERSION: &str = "1.0";

pub use error::{ProtocolError, Result, RpcError, RpcErrorCode};
pub use jsonrpc::{
    JSONRPC_VERSION, MAX_LINE_BYTES, RequestId, RpcNotification, RpcOutcome, RpcRequest,
    RpcResponse, WireMessage, decode_line, encode_line, read_line, write_line,
};
pub use methods::{
    AddEffectParams, AddRuleParams, AppStreamInfo, AssignAppParams, AudioStatus, BatchOperation,
    BatchParams, CreateVirtualParams, DaemonSnapshot, DeleteVirtualParams, DspEffectParams,
    DspSlot, EqBand, EqFilterKind, EventNotification, HelloParams, HelloResult, HistoryEntry,
    ImportAutoEqParams, LinkInfo, LinkParams, ListNodesParams, ListPortsParams, NodeInfo, PortInfo,
    PortPair, PresetNameParams, ProfileNameParams, ProfileSummary, RemoveEffectParams,
    RemoveRuleParams, ReorderEffectsParams, RoutingRule, SavePresetParams, SetBypassParams,
    SetDefaultParams, SetGainParams, SetNodeVolumeParams, SetPanParams, SetSendParams,
    SubscribeParams, TargetNodeParams, ToggleTargetParams, UndoRedoParams, UnlinkParams,
    UpdateEffectParams, UpdateVirtualParams, VirtualNodeInfo,
};
pub use types::{
    ClientSource, Decibels, EventTopic, LinkId, NodeId, NodeKind, Pan, PortDirection, PortId,
    Revision, RuleMatchField, ToggleAction, VirtualNodeKind, default_control_socket_path,
    default_runtime_dir, default_telemetry_socket_path,
};
