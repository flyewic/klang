//! Wire protocol types for Klang (`control.sock` NDJSON JSON-RPC 2.0 + `telemetry.sock` binary frames).
//!
//! This crate is pure `std` (zero async runtime dependencies) so it can be shared cleanly
//! across `klangd`, `klang-engine`, `klang-client`, `klang` CLI, and third-party tools.

mod error;
mod jsonrpc;
pub mod methods;
mod schema;
mod telemetry;
mod types;

/// Current Klang wire protocol version string.
pub const PROTOCOL_VERSION: &str = "1.0";

pub use error::{ProtocolError, Result, RpcError, RpcErrorCode};
pub use jsonrpc::{
    JSONRPC_VERSION, MAX_LINE_BYTES, RequestId, RpcNotification, RpcOutcome, RpcRequest,
    RpcResponse, WireMessage, decode_line, encode_line, read_line, write_line,
};
pub use methods::{
    AddEffectParams, AddMidiBindingParams, AddRuleParams, AppStreamInfo, AssignAppParams,
    AudioStatus, BatchOperation, BatchParams, CreateVirtualParams, DaemonSnapshot,
    DeleteVirtualParams, DspEffectParams, DspPluginFormat, DspPluginInfo, DspPluginParamInfo,
    DspPluginParamsRequest, DspSlot, EqBand, EqFilterKind, EventNotification, HelloParams,
    HelloResult, HistoryEntry, ImportAutoEqParams, LinkInfo, LinkParams, ListNodesParams,
    ListPortsParams, ListPresetsParams, LoadMidiPresetParams, LoadPresetParams, MidiAction,
    MidiBinding, MidiBindingIdParams, MidiButtonMode, MidiInputSummary, MidiLearnState,
    MidiMatcher, MidiPortInfo, MidiPresetInfo, MidiState, MidiTakeover, MidiTaper, NodeInfo,
    PluginIdParams, PluginInfo, PluginLogsParams, PluginLogsResult, PluginRestartPolicy,
    PluginRuntimeState, PortInfo, PortPair, ProfileNameParams, ProfileSummary, RemoveEffectParams,
    RemoveRuleParams, ReorderEffectsParams, RoutingRule, SavePresetParams, ScriptCheckParams,
    ScriptCheckResult, ScriptInfo, ScriptTypesResult, SetBypassParams, SetDefaultParams,
    SetGainParams, SetMidiConfigParams, SetMidiPortParams, SetNodeVolumeParams, SetPanParams,
    SetSendParams, StartMidiLearnParams, SubscribeParams, TargetNodeParams, ToggleTargetParams,
    UndoRedoParams, UnlinkParams, UpdateEffectParams, UpdateVirtualParams, VirtualNodeInfo,
};
pub use schema::{MethodSchema, ProtocolSchema, openrpc_document, protocol_schema};
pub use telemetry::{
    FLAG_HAS_FFT, MAX_FFT_BINS, MAX_TELEMETRY_NODES, METER_RECORD_BYTES, MeterRecord,
    TELEMETRY_HEADER_BYTES, TELEMETRY_MAGIC, TELEMETRY_SUBSCRIBE_BYTES, TELEMETRY_VERSION,
    TelemetryFrame, TelemetrySubscribe, decode_telemetry_frame, encode_telemetry_frame,
    read_telemetry_frame, write_telemetry_frame,
};
pub use types::{
    ClientSource, Decibels, EventTopic, LinkId, NodeId, NodeKind, Pan, PortDirection, PortId,
    Revision, RuleMatchField, ToggleAction, VirtualNodeKind, default_control_socket_path,
    default_runtime_dir, default_telemetry_socket_path,
};
