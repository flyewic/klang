//! Declarative catalog of JSON-RPC methods and their JSON Schemas.

use schemars::{JsonSchema, schema_for};
use serde_json::Value;

use super::{MethodSchema, ProtocolSchema};
use crate::PROTOCOL_VERSION;
use crate::methods::{
    AcquireProfileLeaseParams, AddEffectParams, AddMidiBindingParams, AddPatchbayRuleParams,
    AddRuleParams, AppStreamInfo, AssignAppParams, AssignMidiControlsParams,
    AudioDeviceProfilesInfo, AudioStatus, BatchParams, ChainPresetNameParams, ChainPresetSummary,
    CreateProfileParams, CreateVirtualParams, DaemonInfo, DaemonSnapshot, DeleteVirtualParams,
    DeviceBindingInfo, DiscoverEasyEffectsParams, DspPluginInfo, DspPluginParamInfo,
    DspPluginParamsRequest, DspSlot, EasyEffectsDiscoveryResult, GlobalSettings, HelloParams,
    HelloResult, HistoryEntry, ImportAutoEqParams, ImportEasyEffectsPresetParams,
    ImportEasyEffectsPresetResult, ImportProfileParams, LinkInfo, LinkParams, ListNodesParams,
    ListPortsParams, ListPresetsParams, LoadChainPresetParams, LoadMidiPresetParams,
    LoadPresetParams, MidiBinding, MidiBindingIdParams, MidiState, MidiSurface, MidiSurfaceFile,
    MidiSurfaceIdParams, MigrateEasyEffectsParams, MigrateEasyEffectsResult, NodeInfo,
    PatchbayRule, PluginIdParams, PluginInfo, PluginLogsParams, PluginLogsResult, PortInfo,
    ProfileLeaseInfo, ProfileLeaseTokenParams, ProfileNameParams, ProfileSummary,
    PublishServiceEventParams, RegisterServiceParams, RegisteredServiceResult,
    RemoveDeviceBindingParams, RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams,
    RestartResult, RoutingRule, SaveChainPresetParams, SavePresetParams, ScriptCheckParams,
    ScriptCheckResult, ScriptInfo, ScriptTypesResult, ServiceHeartbeatResult, ServiceInfo,
    ServiceLeaseParams, SetBypassParams, SetClockParams, SetDefaultParams, SetDeviceBindingParams,
    SetDeviceProfileParams, SetGainParams, SetMidiConfigParams, SetMidiPortParams,
    SetNodeVolumeParams, SetPanParams, SetSendParams, SettingsExportResult, SettingsImportParams,
    SettingsImportResult, StartMidiCaptureParams, StartMidiLearnParams, SubscribeParams,
    SystemMetrics, TargetNodeParams, ToggleTargetParams, UndoRedoParams, UnlinkParams,
    UpdateEffectParams, UpdateGlobalSettingsParams, UpdateVirtualParams, VirtualNodeInfo, method,
};

fn schema_value<T: JsonSchema>() -> Value {
    serde_json::to_value(schema_for!(T)).unwrap_or(Value::Null)
}

fn entry(name: &str, summary: &str, params: Option<Value>, result: Option<Value>) -> MethodSchema {
    MethodSchema {
        method: name.to_owned(),
        summary: summary.to_owned(),
        params,
        result,
    }
}

/// Builds the complete machine-readable [`ProtocolSchema`] for `system.schema`.
pub fn protocol_schema() -> ProtocolSchema {
    let mut methods = Vec::with_capacity(48);
    methods.extend(system_methods());
    methods.extend(graph_methods());
    methods.extend(virtual_methods());
    methods.extend(route_methods());
    methods.extend(mixer_methods());
    methods.extend(dsp_methods());
    methods.extend(profile_history_event_methods());
    methods.extend(plugin_and_script_methods());
    methods.extend(midi_methods());
    methods.extend(service_methods());
    methods.extend(config_methods());
    methods.extend(device_methods());
    ProtocolSchema {
        protocol: PROTOCOL_VERSION.to_owned(),
        methods,
    }
}

fn system_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::SYSTEM_HELLO,
            "Negotiate protocol version, register client metadata, and return capabilities and current revision.",
            Some(schema_value::<HelloParams>()),
            Some(schema_value::<HelloResult>()),
        ),
        entry(
            method::SYSTEM_STATUS,
            "Return live audio engine health, sample rate, quantum, latency, xruns, and active profile.",
            None,
            Some(schema_value::<AudioStatus>()),
        ),
        entry(
            method::SYSTEM_SCHEMA,
            "Return machine-readable JSON Schema for all RPC methods, params, and results.",
            None,
            Some(schema_value::<ProtocolSchema>()),
        ),
        entry(
            method::SYSTEM_SNAPSHOT,
            "Return a full authoritative state snapshot at the current revision.",
            None,
            Some(schema_value::<DaemonSnapshot>()),
        ),
        entry(
            method::SYSTEM_SET_CLOCK,
            "Override or reset PipeWire clock sample rate and/or quantum via settings metadata.",
            Some(schema_value::<SetClockParams>()),
            Some(schema_value::<AudioStatus>()),
        ),
        entry(
            method::SYSTEM_INFO,
            "Return the running daemon version, install source, supervisor, and whether its binary was replaced on disk.",
            None,
            Some(schema_value::<DaemonInfo>()),
        ),
        entry(
            method::SYSTEM_METRICS,
            "Return on-demand audio latency, DSP CPU utilization, and memory usage (RSS) for running Klang processes.",
            None,
            Some(schema_value::<SystemMetrics>()),
        ),
        entry(
            method::SYSTEM_RESTART,
            "Hand live state to the next process, then restart klangd (systemd exit 75 or in-place exec).",
            None,
            Some(schema_value::<RestartResult>()),
        ),
    ]
}

fn graph_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::GRAPH_LIST_NODES,
            "List PipeWire nodes, optionally filtered by kind or Klang ownership.",
            Some(schema_value::<ListNodesParams>()),
            Some(schema_value::<Vec<NodeInfo>>()),
        ),
        entry(
            method::GRAPH_LIST_PORTS,
            "List ports for a single node or the entire PipeWire graph.",
            Some(schema_value::<ListPortsParams>()),
            Some(schema_value::<Vec<PortInfo>>()),
        ),
        entry(
            method::GRAPH_LIST_LINKS,
            "List active PipeWire links.",
            None,
            Some(schema_value::<Vec<LinkInfo>>()),
        ),
        entry(
            method::GRAPH_LINK,
            "Create a channel-matched link between two nodes, or explicit `port_pairs` when provided.",
            Some(schema_value::<LinkParams>()),
            Some(schema_value::<Vec<LinkInfo>>()),
        ),
        entry(
            method::GRAPH_UNLINK,
            "Remove a link by ID or all links between two nodes.",
            Some(schema_value::<UnlinkParams>()),
            None,
        ),
        entry(
            method::GRAPH_SET_DEFAULT,
            "Set the system default sink or source via PipeWire default metadata.",
            Some(schema_value::<SetDefaultParams>()),
            None,
        ),
        entry(
            method::GRAPH_SET_NODE_VOLUME,
            "Set volume (dB) or mute state on any PipeWire node.",
            Some(schema_value::<SetNodeVolumeParams>()),
            None,
        ),
    ]
}

fn virtual_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::VIRTUAL_CREATE,
            "Create a Klang-managed virtual sink or virtual source.",
            Some(schema_value::<CreateVirtualParams>()),
            Some(schema_value::<VirtualNodeInfo>()),
        ),
        entry(
            method::VIRTUAL_UPDATE,
            "Rename or update display properties of a Klang-managed virtual node.",
            Some(schema_value::<UpdateVirtualParams>()),
            Some(schema_value::<VirtualNodeInfo>()),
        ),
        entry(
            method::VIRTUAL_DELETE,
            "Destroy a Klang-managed virtual sink or source and clean up its links.",
            Some(schema_value::<DeleteVirtualParams>()),
            None,
        ),
        entry(
            method::VIRTUAL_LIST,
            "List all Klang-managed virtual nodes and their live PipeWire IDs.",
            None,
            Some(schema_value::<Vec<VirtualNodeInfo>>()),
        ),
    ]
}

fn route_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::ROUTE_LIST_APPS,
            "List active application audio streams and their current routing target.",
            None,
            Some(schema_value::<Vec<AppStreamInfo>>()),
        ),
        entry(
            method::ROUTE_ASSIGN_APP,
            "Route an active app stream to a target sink or source, optionally persisting a rule (defaults to global.remember_app_routes when remember is omitted).",
            Some(schema_value::<AssignAppParams>()),
            None,
        ),
        entry(
            method::ROUTE_RULES_LIST,
            "List persistent application auto-routing rules.",
            None,
            Some(schema_value::<Vec<RoutingRule>>()),
        ),
        entry(
            method::ROUTE_RULES_ADD,
            "Add or update a persistent application auto-routing rule (replaces an existing rule with the same match_field and pattern).",
            Some(schema_value::<AddRuleParams>()),
            Some(schema_value::<RoutingRule>()),
        ),
        entry(
            method::ROUTE_RULES_REMOVE,
            "Remove a persistent auto-routing rule by ID.",
            Some(schema_value::<RemoveRuleParams>()),
            None,
        ),
        entry(
            method::ROUTE_PATCHBAY_LIST,
            "List persistent port-to-port patchbay connection rules.",
            None,
            Some(schema_value::<Vec<PatchbayRule>>()),
        ),
        entry(
            method::ROUTE_PATCHBAY_ADD,
            "Add a persistent port-to-port patchbay connect or block rule.",
            Some(schema_value::<AddPatchbayRuleParams>()),
            Some(schema_value::<PatchbayRule>()),
        ),
        entry(
            method::ROUTE_PATCHBAY_REMOVE,
            "Remove a persistent patchbay connection rule by ID.",
            Some(schema_value::<RemoveRuleParams>()),
            None,
        ),
    ]
}

fn mixer_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::MIXER_SET_GAIN,
            "Set node gain in dB; gains above the daemon safety ceiling are rejected with SAFETY_LIMIT rather than clamped.",
            Some(schema_value::<SetGainParams>()),
            None,
        ),
        entry(
            method::MIXER_SET_PAN,
            "Set stereo balance pan in [-1.0, 1.0].",
            Some(schema_value::<SetPanParams>()),
            None,
        ),
        entry(
            method::MIXER_SET_MUTE,
            "Set or toggle mute state on a node.",
            Some(schema_value::<ToggleTargetParams>()),
            None,
        ),
        entry(
            method::MIXER_SET_SOLO,
            "Set or toggle solo state on a node.",
            Some(schema_value::<ToggleTargetParams>()),
            None,
        ),
        entry(
            method::MIXER_SET_MONO,
            "Set or toggle mono sum on a node.",
            Some(schema_value::<ToggleTargetParams>()),
            None,
        ),
        entry(
            method::MIXER_SET_SEND,
            "Enable, disable, or set per-send gain from a strip to an output bus.",
            Some(schema_value::<SetSendParams>()),
            None,
        ),
    ]
}

#[expect(
    clippy::too_many_lines,
    reason = "declarative catalog of dsp.* RPC methods"
)]
fn dsp_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::DSP_GET_CHAIN,
            "Inspect the ordered inline DSP chain on a virtual node or hardware device (device FX).",
            Some(schema_value::<TargetNodeParams>()),
            Some(schema_value::<Vec<DspSlot>>()),
        ),
        entry(
            method::DSP_ADD_EFFECT,
            "Append or insert a DSP effect into a node's chain.",
            Some(schema_value::<AddEffectParams>()),
            Some(schema_value::<DspSlot>()),
        ),
        entry(
            method::DSP_UPDATE_EFFECT,
            "Update parameters of an existing DSP effect slot.",
            Some(schema_value::<UpdateEffectParams>()),
            Some(schema_value::<DspSlot>()),
        ),
        entry(
            method::DSP_SET_BYPASS,
            "Bypass or enable a single effect slot or the entire node DSP chain.",
            Some(schema_value::<SetBypassParams>()),
            None,
        ),
        entry(
            method::DSP_REORDER,
            "Reorder effect slots in a node's DSP chain.",
            Some(schema_value::<ReorderEffectsParams>()),
            None,
        ),
        entry(
            method::DSP_REMOVE_EFFECT,
            "Remove an effect slot from a node's DSP chain.",
            Some(schema_value::<RemoveEffectParams>()),
            None,
        ),
        entry(
            method::DSP_IMPORT_AUTOEQ,
            "Parse and apply an AutoEQ / EqualizerAPO .txt profile to a node's Parametric EQ.",
            Some(schema_value::<ImportAutoEqParams>()),
            Some(schema_value::<DspSlot>()),
        ),
        entry(
            method::DSP_EXPORT_AUTOEQ,
            "Export a node's Parametric EQ to AutoEQ .txt format.",
            Some(schema_value::<TargetNodeParams>()),
            Some(schema_value::<String>()),
        ),
        entry(
            method::DSP_PRESETS_LIST,
            "List saved per-effect DSP presets.",
            Some(schema_value::<ListPresetsParams>()),
            Some(schema_value::<Vec<String>>()),
        ),
        entry(
            method::DSP_PRESETS_LOAD,
            "Load a saved preset into a DSP effect slot.",
            Some(schema_value::<LoadPresetParams>()),
            None,
        ),
        entry(
            method::DSP_PRESETS_SAVE,
            "Save a DSP effect slot's current parameters as a named preset.",
            Some(schema_value::<SavePresetParams>()),
            None,
        ),
        entry(
            method::DSP_CHAINS_LIST,
            "List saved whole-chain DSP presets under $XDG_CONFIG_HOME/klang/chains/.",
            None,
            Some(schema_value::<Vec<ChainPresetSummary>>()),
        ),
        entry(
            method::DSP_CHAINS_SAVE,
            "Save a node's full ordered DSP chain as a named chain preset.",
            Some(schema_value::<SaveChainPresetParams>()),
            Some(schema_value::<ChainPresetSummary>()),
        ),
        entry(
            method::DSP_CHAINS_LOAD,
            "Load a named whole-chain DSP preset onto a virtual node or hardware device (undoable).",
            Some(schema_value::<LoadChainPresetParams>()),
            Some(schema_value::<Vec<DspSlot>>()),
        ),
        entry(
            method::DSP_CHAINS_DELETE,
            "Delete a saved whole-chain DSP preset from $XDG_CONFIG_HOME/klang/chains/.",
            Some(schema_value::<ChainPresetNameParams>()),
            None,
        ),
        entry(
            method::DSP_AB_STORE,
            "Snapshot a node's current DSP chain into its per-node B slot for A/B comparison.",
            Some(schema_value::<TargetNodeParams>()),
            None,
        ),
        entry(
            method::DSP_AB_SWAP,
            "Swap a node's live DSP chain (A) with its stored B snapshot (undoable).",
            Some(schema_value::<TargetNodeParams>()),
            Some(schema_value::<Vec<DspSlot>>()),
        ),
        entry(
            method::DSP_AB_CLEAR,
            "Clear a node's stored B comparison snapshot.",
            Some(schema_value::<TargetNodeParams>()),
            None,
        ),
        entry(
            method::DSP_PLUGINS_LIST,
            "List discovered Tier 3 native CLAP and LV2 DSP plugins on the host.",
            None,
            Some(schema_value::<Vec<DspPluginInfo>>()),
        ),
        entry(
            method::DSP_PLUGINS_PARAMS,
            "Inspect exposed parameter metadata for a Tier 3 native CLAP or LV2 DSP plugin.",
            Some(schema_value::<DspPluginParamsRequest>()),
            Some(schema_value::<Vec<DspPluginParamInfo>>()),
        ),
    ]
}

fn profile_history_event_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::PROFILE_LIST,
            "List saved topology profiles.",
            None,
            Some(schema_value::<Vec<ProfileSummary>>()),
        ),
        entry(
            method::PROFILE_CREATE,
            "Create a new named topology profile (copying current state or empty), optionally activating it.",
            Some(schema_value::<CreateProfileParams>()),
            Some(schema_value::<ProfileSummary>()),
        ),
        entry(
            method::PROFILE_LOAD,
            "Switch active profile and reconcile PipeWire nodes, links, and DSP chains.",
            Some(schema_value::<ProfileNameParams>()),
            None,
        ),
        entry(
            method::PROFILE_SAVE,
            "Save the current live topology to a named profile.",
            Some(schema_value::<ProfileNameParams>()),
            None,
        ),
        entry(
            method::PROFILE_DELETE,
            "Delete a saved topology profile.",
            Some(schema_value::<ProfileNameParams>()),
            None,
        ),
        entry(
            method::PROFILE_LEASES_ACQUIRE,
            "Acquire a tokenized TTL profile override lease (highest priority wins).",
            Some(schema_value::<AcquireProfileLeaseParams>()),
            Some(schema_value::<ProfileLeaseInfo>()),
        ),
        entry(
            method::PROFILE_LEASES_HEARTBEAT,
            "Renew an active profile override lease TTL.",
            Some(schema_value::<ProfileLeaseTokenParams>()),
            Some(schema_value::<ProfileLeaseInfo>()),
        ),
        entry(
            method::PROFILE_LEASES_RELEASE,
            "Release a profile override lease and restore the next active lease or base profile.",
            Some(schema_value::<ProfileLeaseTokenParams>()),
            None,
        ),
        entry(
            method::PROFILE_LEASES_LIST,
            "List all active (non-expired) profile override leases.",
            None,
            Some(schema_value::<Vec<ProfileLeaseInfo>>()),
        ),
        entry(
            method::HISTORY_BATCH,
            "Execute multiple mutations as a single atomic, undoable transaction.",
            Some(schema_value::<BatchParams>()),
            Some(schema_value::<HistoryEntry>()),
        ),
        entry(
            method::HISTORY_UNDO,
            "Revert the most recent transaction(s) on the unified undo stack.",
            Some(schema_value::<UndoRedoParams>()),
            Some(schema_value::<Vec<HistoryEntry>>()),
        ),
        entry(
            method::HISTORY_REDO,
            "Re-apply the most recently undone transaction(s).",
            Some(schema_value::<UndoRedoParams>()),
            Some(schema_value::<Vec<HistoryEntry>>()),
        ),
        entry(
            method::HISTORY_LIST,
            "List recent undo/redo history entries.",
            None,
            Some(schema_value::<Vec<HistoryEntry>>()),
        ),
        entry(
            method::EVENTS_SUBSCRIBE,
            "Subscribe to live push notifications for one or more topics.",
            Some(schema_value::<SubscribeParams>()),
            None,
        ),
        entry(
            method::EVENTS_UNSUBSCRIBE,
            "Unsubscribe from one or more live event topics.",
            Some(schema_value::<SubscribeParams>()),
            None,
        ),
    ]
}

fn plugin_and_script_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::PLUGINS_LIST,
            "List discovered Tier 1 out-of-process integration plugins and their runtime state.",
            None,
            Some(schema_value::<Vec<PluginInfo>>()),
        ),
        entry(
            method::PLUGINS_STATUS,
            "Return supervision status for a single integration plugin.",
            Some(schema_value::<PluginIdParams>()),
            Some(schema_value::<PluginInfo>()),
        ),
        entry(
            method::PLUGINS_ENABLE,
            "Enable and start supervision for an integration plugin.",
            Some(schema_value::<PluginIdParams>()),
            Some(schema_value::<PluginInfo>()),
        ),
        entry(
            method::PLUGINS_DISABLE,
            "Disable and cleanly stop a running integration plugin.",
            Some(schema_value::<PluginIdParams>()),
            Some(schema_value::<PluginInfo>()),
        ),
        entry(
            method::PLUGINS_RELOAD,
            "Re-read plugin.toml and restart an enabled integration plugin.",
            Some(schema_value::<PluginIdParams>()),
            Some(schema_value::<PluginInfo>()),
        ),
        entry(
            method::PLUGINS_LOGS,
            "Return recent captured stderr log lines for an integration plugin.",
            Some(schema_value::<PluginLogsParams>()),
            Some(schema_value::<PluginLogsResult>()),
        ),
        entry(
            method::SCRIPTS_LIST,
            "List discovered Tier 2 Luau automation scripts and their registered hooks.",
            None,
            Some(schema_value::<Vec<ScriptInfo>>()),
        ),
        entry(
            method::SCRIPTS_RELOAD,
            "Reload all Luau automation scripts from the scripts directory.",
            None,
            Some(schema_value::<Vec<ScriptInfo>>()),
        ),
        entry(
            method::SCRIPTS_CHECK,
            "Validate and lint a Luau automation script inside the sandbox without applying mutations.",
            Some(schema_value::<ScriptCheckParams>()),
            Some(schema_value::<ScriptCheckResult>()),
        ),
        entry(
            method::SCRIPTS_TYPES,
            "Return the canonical klang.d.luau type definition file for --!strict checking and luau-lsp.",
            None,
            Some(schema_value::<ScriptTypesResult>()),
        ),
    ]
}

fn midi_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::MIDI_STATE,
            "Return live MIDI availability, discovered input ports, bindings, learn state, last input, and presets.",
            None,
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_SET_PORT_ENABLED,
            "Enable or disable listening on a MIDI input port and persist the preference.",
            Some(schema_value::<SetMidiPortParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_ADD_BINDING,
            "Add a new MIDI control binding and persist midi.toml.",
            Some(schema_value::<AddMidiBindingParams>()),
            Some(schema_value::<MidiBinding>()),
        ),
        entry(
            method::MIDI_UPDATE_BINDING,
            "Update an existing MIDI control binding by ID and persist midi.toml.",
            Some(schema_value::<MidiBinding>()),
            Some(schema_value::<MidiBinding>()),
        ),
        entry(
            method::MIDI_REMOVE_BINDING,
            "Remove a MIDI control binding by ID and persist midi.toml.",
            Some(schema_value::<MidiBindingIdParams>()),
            None,
        ),
        entry(
            method::MIDI_LEARN_START,
            "Start an interactive MIDI Learn session to bind an existing row or create a new binding.",
            Some(schema_value::<StartMidiLearnParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_LEARN_CANCEL,
            "Cancel any active MIDI Learn session.",
            None,
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_SET_CONFIG,
            "Update global MIDI settings such as ADC idle deadband.",
            Some(schema_value::<SetMidiConfigParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_LOAD_PRESET,
            "Load a built-in hardware controller preset mapped onto current virtual channels.",
            Some(schema_value::<LoadMidiPresetParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_SAVE_SURFACE,
            "Create or replace a controller surface (layout of named controls) and re-sync bindings attached to its controls.",
            Some(schema_value::<MidiSurface>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_REMOVE_SURFACE,
            "Remove a controller surface; bindings attached to it keep their matchers but are detached.",
            Some(schema_value::<MidiSurfaceIdParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_CAPTURE_START,
            "Start capturing a surface control by moving it (walk-the-board), or discover mode when control_id is omitted.",
            Some(schema_value::<StartMidiCaptureParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_CAPTURE_CANCEL,
            "End any active surface capture session.",
            None,
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_ASSIGN_CONTROLS,
            "Assign actions to surface controls per shift layer, replacing each control's bindings on that layer.",
            Some(schema_value::<AssignMidiControlsParams>()),
            Some(schema_value::<MidiState>()),
        ),
        entry(
            method::MIDI_EXPORT_SURFACE,
            "Export a controller surface as a standalone, shareable TOML file.",
            Some(schema_value::<MidiSurfaceIdParams>()),
            Some(schema_value::<MidiSurfaceFile>()),
        ),
        entry(
            method::MIDI_IMPORT_SURFACE,
            "Import a controller surface from a standalone TOML file.",
            Some(schema_value::<MidiSurfaceFile>()),
            Some(schema_value::<MidiState>()),
        ),
    ]
}

fn service_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::SERVICES_REGISTER,
            "Register an external service namespace and capability set on the current control.sock connection.",
            Some(schema_value::<RegisterServiceParams>()),
            Some(schema_value::<RegisteredServiceResult>()),
        ),
        entry(
            method::SERVICES_HEARTBEAT,
            "Renew the lease TTL for an active registered service.",
            Some(schema_value::<ServiceLeaseParams>()),
            Some(schema_value::<ServiceHeartbeatResult>()),
        ),
        entry(
            method::SERVICES_UNREGISTER,
            "Release a registered service namespace cleanly before disconnecting.",
            Some(schema_value::<ServiceLeaseParams>()),
            None,
        ),
        entry(
            method::SERVICES_LIST,
            "List currently registered external services and their advertised capabilities.",
            None,
            Some(schema_value::<Vec<ServiceInfo>>()),
        ),
        entry(
            method::SERVICES_PUBLISH_EVENT,
            "Publish an event notification on a topic owned by a registered service.",
            Some(schema_value::<PublishServiceEventParams>()),
            None,
        ),
    ]
}

fn config_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::CONFIG_GET,
            "Return current global daemon settings from config.toml (including auto_save and default_profile).",
            None,
            Some(schema_value::<GlobalSettings>()),
        ),
        entry(
            method::CONFIG_UPDATE,
            "Update one or more global daemon settings and persist config.toml.",
            Some(schema_value::<UpdateGlobalSettingsParams>()),
            Some(schema_value::<GlobalSettings>()),
        ),
        entry(
            method::CONFIG_EXPORT,
            "Export global settings, saved profiles, per-effect presets, and MIDI config as a versioned TOML bundle.",
            None,
            Some(schema_value::<SettingsExportResult>()),
        ),
        entry(
            method::CONFIG_IMPORT,
            "Validate and import a versioned TOML settings bundle into klangd's config store.",
            Some(schema_value::<SettingsImportParams>()),
            Some(schema_value::<SettingsImportResult>()),
        ),
        entry(
            method::CONFIG_EXPORT_PROFILE,
            "Export a single saved topology profile as pretty-printed TOML.",
            Some(schema_value::<ProfileNameParams>()),
            Some(schema_value::<String>()),
        ),
        entry(
            method::CONFIG_IMPORT_PROFILE,
            "Import a standalone topology profile TOML under a name, optionally activating it.",
            Some(schema_value::<ImportProfileParams>()),
            Some(schema_value::<ProfileSummary>()),
        ),
        entry(
            method::CONFIG_EASYEFFECTS_DISCOVER,
            "Discover local EasyEffects config directories, presets, and device autoload rules.",
            Some(schema_value::<DiscoverEasyEffectsParams>()),
            Some(schema_value::<EasyEffectsDiscoveryResult>()),
        ),
        entry(
            method::CONFIG_EASYEFFECTS_IMPORT_PRESET,
            "Convert an EasyEffects preset JSON into Klang DSP effects, optionally applying to a target node or saving as presets.",
            Some(schema_value::<ImportEasyEffectsPresetParams>()),
            Some(schema_value::<ImportEasyEffectsPresetResult>()),
        ),
        entry(
            method::CONFIG_EASYEFFECTS_MIGRATE,
            "Migrate an EasyEffects config directory (presets and autoload device FX) into Klang profiles and presets.",
            Some(schema_value::<MigrateEasyEffectsParams>()),
            Some(schema_value::<MigrateEasyEffectsResult>()),
        ),
    ]
}

fn device_methods() -> Vec<MethodSchema> {
    vec![
        entry(
            method::DEVICES_LIST,
            "List configured hardware device bindings, active PipeWire matches, fallback resolution, and per-device DSP chains.",
            None,
            Some(schema_value::<Vec<DeviceBindingInfo>>()),
        ),
        entry(
            method::DEVICES_SET,
            "Create or update a persistent hardware device binding ([devices.<alias>]) and reconcile sends and device DSP.",
            Some(schema_value::<SetDeviceBindingParams>()),
            Some(schema_value::<DeviceBindingInfo>()),
        ),
        entry(
            method::DEVICES_REMOVE,
            "Remove a persistent hardware device binding by alias and reconcile sends and device DSP.",
            Some(schema_value::<RemoveDeviceBindingParams>()),
            None,
        ),
        entry(
            method::DEVICES_PROFILES_LIST,
            "List PipeWire hardware audio devices (cards) and their selectable card profiles.",
            None,
            Some(schema_value::<Vec<AudioDeviceProfilesInfo>>()),
        ),
        entry(
            method::DEVICES_PROFILES_SET,
            "Switch a PipeWire hardware audio device to a different card profile index (thin pass-through to SPA_PARAM_Profile).",
            Some(schema_value::<SetDeviceProfileParams>()),
            None,
        ),
    ]
}
