//! Wire protocol types for Klang (`control.sock` NDJSON JSON-RPC 2.0 + `telemetry.sock` binary frames).
//!
//! This crate is pure `std` (zero async runtime dependencies) so it can be shared cleanly
//! across `klangd`, `klang-engine`, `klang-client`, `klang` CLI, and third-party tools.

mod error;
mod glob;
mod jsonrpc;
pub mod methods;
mod schema;
mod telemetry;
mod types;

/// Current Klang wire protocol version string.
pub const PROTOCOL_VERSION: &str = "1.0";

/// Parses a strict `major.minor` or `major.minor.patch` numeric version and returns its major
/// component. Rejects whitespace, signs (`+`/`-`), empty segments, and non-digit components.
fn parse_protocol_major(version: &str) -> Option<u64> {
    let mut parts = version.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let valid_segment = |seg: &str| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit());
    if !valid_segment(major) || !valid_segment(minor) {
        return None;
    }
    if let Some(p) = patch
        && !valid_segment(p)
    {
        return None;
    }
    major.parse::<u64>().ok()
}

/// Returns whether `version` is a valid `major.minor[.patch]` version whose major component
/// matches [`PROTOCOL_VERSION`].
///
/// The wire protocol is compatible across minor versions within one major version. Malformed or
/// empty version strings are incompatible.
pub fn protocol_is_compatible(version: &str) -> bool {
    matches!(
        (
            parse_protocol_major(PROTOCOL_VERSION),
            parse_protocol_major(version),
        ),
        (Some(expected), Some(actual)) if expected == actual
    )
}

pub use error::{ProtocolError, Result, RpcError, RpcErrorCode};
pub use glob::glob_matches_ignore_case;
pub use jsonrpc::{
    JSONRPC_VERSION, MAX_LINE_BYTES, RequestId, RpcNotification, RpcOutcome, RpcRequest,
    RpcResponse, WireMessage, decode_line, encode_line, read_line, write_line,
};
pub use methods::{
    AcquireProfileLeaseParams, AddEffectParams, AddMidiBindingParams, AddPatchbayRuleParams,
    AddRuleParams, AppStreamInfo, AssignAppParams, AssignMidiControlsParams,
    AudioDeviceProfilesInfo, AudioStatus, BatchOperation, BatchParams, CardProfileInfo,
    ChainPresetNameParams, ChainPresetSummary, CreateProfileParams, CreateVirtualParams,
    DEFAULT_PROFILE_LEASE_TTL_SECS, DEFAULT_SERVICE_REQUEST_TIMEOUT_MS, DEFAULT_SERVICE_TTL_SECS,
    DaemonInfo, DaemonSnapshot, DeleteVirtualParams, DeviceBindingInfo, DiscoverEasyEffectsParams,
    DspEffectParams, DspPluginFormat, DspPluginInfo, DspPluginParamInfo, DspPluginParamsRequest,
    DspSlot, EasyEffectsAutoloadInfo, EasyEffectsDirection, EasyEffectsDiscoveryResult,
    EasyEffectsPresetInfo, EqBand, EqChannel, EqFilterKind, EventNotification, GlobalSettings,
    HelloParams, HelloResult, HistoryEntry, ImportAutoEqParams, ImportEasyEffectsPresetParams,
    ImportEasyEffectsPresetResult, ImportProfileParams, InstallSource, LinkInfo, LinkParams,
    ListNodesParams, ListPortsParams, ListPresetsParams, LoadChainPresetParams,
    LoadMidiPresetParams, LoadPresetParams, MAX_MIDI_LAYER, MAX_PROFILE_LEASE_TTL_SECS,
    MAX_SERVICE_REQUEST_TIMEOUT_MS, MAX_SERVICE_TTL_SECS, MIN_PROFILE_LEASE_TTL_SECS,
    MIN_SERVICE_REQUEST_TIMEOUT_MS, MIN_SERVICE_TTL_SECS, MidiAction, MidiBinding,
    MidiBindingIdParams, MidiButtonMode, MidiCaptureEvent, MidiCaptureState, MidiControl,
    MidiControlAssignment, MidiControlKind, MidiControlRef, MidiDetectedControl, MidiFeedback,
    MidiInputMode, MidiInputSummary, MidiLearnState, MidiMatcher, MidiPortInfo, MidiPresetInfo,
    MidiRelativeEncoding, MidiState, MidiSurface, MidiSurfaceFile, MidiSurfaceIdParams,
    MidiSurfaceTemplate, MidiTakeover, MidiTaper, MigrateEasyEffectsParams,
    MigrateEasyEffectsResult, NodeInfo, PatchbayRule, PatchbayRuleAction, PluginIdParams,
    PluginInfo, PluginLogsParams, PluginLogsResult, PluginRestartPolicy, PluginRuntimeState,
    PortInfo, PortPair, ProcessKind, ProcessMetrics, ProfileLeaseInfo, ProfileLeaseTokenParams,
    ProfileNameParams, ProfileSummary, PublishServiceEventParams, RESERVED_SERVICE_NAMESPACES,
    RegisterServiceParams, RegisteredServiceResult, RemoveDeviceBindingParams, RemoveEffectParams,
    RemoveRuleParams, ReorderEffectsParams, RestartMode, RestartResult, RoutingRule,
    SaveChainPresetParams, SavePresetParams, ScriptCheckParams, ScriptCheckResult, ScriptInfo,
    ScriptTypesResult, ServiceHeartbeatResult, ServiceInfo, ServiceLeaseParams, SetBypassParams,
    SetClockParams, SetDefaultParams, SetDeviceBindingParams, SetDeviceProfileParams,
    SetGainParams, SetMidiConfigParams, SetMidiPortParams, SetNodeVolumeParams, SetPanParams,
    SetSendParams, SettingsExportResult, SettingsImportMode, SettingsImportParams,
    SettingsImportResult, SkippedEasyEffectsPluginInfo, StartMidiCaptureParams,
    StartMidiLearnParams, StreamDirection, SubscribeParams, Supervisor, SystemMetrics,
    TargetNodeParams, TestSignalKind, ToggleTargetParams, UndoRedoParams, UnlinkParams,
    UpdateEffectParams, UpdateGlobalSettingsParams, UpdateState, UpdateVirtualParams,
    VirtualNodeInfo, parse_version, port_glob_matches,
};
pub use schema::{MethodSchema, ProtocolSchema, openrpc_document, protocol_schema};
pub use telemetry::{
    FLAG_HAS_FFT, MAX_FFT_BINS, MAX_TELEMETRY_NODES, METER_RECORD_BYTES, MeterRecord,
    TELEMETRY_HEADER_BYTES, TELEMETRY_MAGIC, TELEMETRY_SUBSCRIBE_BYTES, TELEMETRY_VERSION,
    TelemetryFrame, TelemetryHeader, TelemetrySubscribe, decode_telemetry_frame,
    decode_telemetry_payload, encode_telemetry_frame, parse_telemetry_header, read_telemetry_frame,
    write_telemetry_frame,
};
pub use types::{
    ClientSource, Decibels, EventTopic, LinkId, NodeId, NodeKind, Pan, PortDirection, PortId,
    Revision, RuleMatchField, ToggleAction, VirtualNodeKind, default_control_socket_path,
    default_runtime_dir, default_telemetry_socket_path, resolve_control_socket_path,
    resolve_telemetry_socket_path,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_compatibility_checks_major_version() {
        assert!(protocol_is_compatible(PROTOCOL_VERSION));
        assert!(protocol_is_compatible("1.9"));
        assert!(protocol_is_compatible("1.0.3"));
        assert!(!protocol_is_compatible("1"));
        assert!(!protocol_is_compatible("1."));
        assert!(!protocol_is_compatible("1.bad"));
        assert!(!protocol_is_compatible("1.0."));
        assert!(!protocol_is_compatible("1.0.3.4"));
        assert!(!protocol_is_compatible("+1.0"));
        assert!(!protocol_is_compatible(" 1.0"));
        assert!(!protocol_is_compatible("1.0 "));
        assert!(!protocol_is_compatible("2.0"));
        assert!(!protocol_is_compatible("0.9"));
        assert!(!protocol_is_compatible(""));
        assert!(!protocol_is_compatible("v1.0"));
        assert!(!protocol_is_compatible("1x.0"));
    }
}
