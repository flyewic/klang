//! Typed RPC request parameters, response payloads, and snapshot models for all protocol namespaces.

mod config;
mod devices;
mod dsp;
mod graph;
mod midi;
mod mixer;
mod plugins;
mod profile_history;
mod routing;
mod scripts;
mod services;
mod system;
mod virtual_node;

pub use config::{
    DiscoverEasyEffectsParams, EasyEffectsAutoloadInfo, EasyEffectsDirection,
    EasyEffectsDiscoveryResult, EasyEffectsPresetInfo, GlobalSettings,
    ImportEasyEffectsPresetParams, ImportEasyEffectsPresetResult, ImportProfileParams,
    MigrateEasyEffectsParams, MigrateEasyEffectsResult, SettingsExportResult, SettingsImportMode,
    SettingsImportParams, SettingsImportResult, SkippedEasyEffectsPluginInfo,
    UpdateGlobalSettingsParams,
};

pub use devices::{
    AudioDeviceProfilesInfo, CardProfileInfo, DeviceBindingInfo, RemoveDeviceBindingParams,
    SetDeviceBindingParams, SetDeviceProfileParams,
};
pub use dsp::{
    AddEffectParams, ChainPresetNameParams, ChainPresetSummary, DspEffectParams, DspPluginFormat,
    DspPluginInfo, DspPluginParamInfo, DspPluginParamsRequest, DspSlot, EqBand, EqChannel,
    EqFilterKind, ImportAutoEqParams, ListPresetsParams, LoadChainPresetParams, LoadPresetParams,
    RemoveEffectParams, ReorderEffectsParams, SaveChainPresetParams, SavePresetParams,
    SetBypassParams, TargetNodeParams, TestSignalKind, UpdateEffectParams,
};
pub use graph::{
    LinkInfo, LinkParams, ListNodesParams, ListPortsParams, NodeInfo, PortInfo, PortPair,
    SetDefaultParams, SetNodeVolumeParams, UnlinkParams,
};
pub use midi::{
    AddMidiBindingParams, AssignMidiControlsParams, LoadMidiPresetParams, MAX_MIDI_LAYER,
    MidiAction, MidiBinding, MidiBindingIdParams, MidiButtonMode, MidiCaptureEvent,
    MidiCaptureState, MidiControl, MidiControlAssignment, MidiControlKind, MidiControlRef,
    MidiDetectedControl, MidiFeedback, MidiInputMode, MidiInputSummary, MidiLearnState,
    MidiMatcher, MidiPortInfo, MidiPresetInfo, MidiRelativeEncoding, MidiState, MidiSurface,
    MidiSurfaceFile, MidiSurfaceIdParams, MidiSurfaceTemplate, MidiTakeover, MidiTaper,
    SetMidiConfigParams, SetMidiPortParams, StartMidiCaptureParams, StartMidiLearnParams,
    port_glob_matches,
};
pub use mixer::{SetGainParams, SetPanParams, SetSendParams, ToggleTargetParams};
pub use plugins::{
    PluginIdParams, PluginInfo, PluginLogsParams, PluginLogsResult, PluginRestartPolicy,
    PluginRuntimeState,
};
pub use profile_history::{
    AcquireProfileLeaseParams, BatchOperation, BatchParams, CreateProfileParams,
    DEFAULT_PROFILE_LEASE_TTL_SECS, EventNotification, HistoryEntry, MAX_PROFILE_LEASE_TTL_SECS,
    MIN_PROFILE_LEASE_TTL_SECS, ProfileLeaseInfo, ProfileLeaseTokenParams, ProfileNameParams,
    ProfileSummary, SubscribeParams, UndoRedoParams,
};
pub use routing::{
    AddPatchbayRuleParams, AddRuleParams, AppStreamInfo, AssignAppParams, PatchbayRule,
    PatchbayRuleAction, RemoveRuleParams, RoutingRule, StreamDirection,
};
pub use scripts::{ScriptCheckParams, ScriptCheckResult, ScriptInfo, ScriptTypesResult};
pub use services::{
    DEFAULT_SERVICE_REQUEST_TIMEOUT_MS, DEFAULT_SERVICE_TTL_SECS, MAX_SERVICE_REQUEST_TIMEOUT_MS,
    MAX_SERVICE_TTL_SECS, MIN_SERVICE_REQUEST_TIMEOUT_MS, MIN_SERVICE_TTL_SECS,
    PublishServiceEventParams, RESERVED_SERVICE_NAMESPACES, RegisterServiceParams,
    RegisteredServiceResult, ServiceHeartbeatResult, ServiceInfo, ServiceLeaseParams,
};
pub use system::{
    AudioStatus, DaemonInfo, DaemonSnapshot, HelloParams, HelloResult, InstallSource, ProcessKind,
    ProcessMetrics, RestartMode, RestartResult, SetClockParams, Supervisor, SystemMetrics,
    UpdateState, parse_version,
};
pub use virtual_node::{
    CreateVirtualParams, DeleteVirtualParams, UpdateVirtualParams, VirtualNodeInfo,
};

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
    /// `system.set_clock`
    pub const SYSTEM_SET_CLOCK: &str = "system.set_clock";
    /// `system.info`
    pub const SYSTEM_INFO: &str = "system.info";
    /// `system.metrics`
    pub const SYSTEM_METRICS: &str = "system.metrics";
    /// `system.restart`
    pub const SYSTEM_RESTART: &str = "system.restart";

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
    /// `route.patchbay.list`
    pub const ROUTE_PATCHBAY_LIST: &str = "route.patchbay.list";
    /// `route.patchbay.add`
    pub const ROUTE_PATCHBAY_ADD: &str = "route.patchbay.add";
    /// `route.patchbay.remove`
    pub const ROUTE_PATCHBAY_REMOVE: &str = "route.patchbay.remove";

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
    /// `dsp.chains.list`
    pub const DSP_CHAINS_LIST: &str = "dsp.chains.list";
    /// `dsp.chains.save`
    pub const DSP_CHAINS_SAVE: &str = "dsp.chains.save";
    /// `dsp.chains.load`
    pub const DSP_CHAINS_LOAD: &str = "dsp.chains.load";
    /// `dsp.chains.delete`
    pub const DSP_CHAINS_DELETE: &str = "dsp.chains.delete";
    /// `dsp.ab.store`
    pub const DSP_AB_STORE: &str = "dsp.ab.store";
    /// `dsp.ab.swap`
    pub const DSP_AB_SWAP: &str = "dsp.ab.swap";
    /// `dsp.ab.clear`
    pub const DSP_AB_CLEAR: &str = "dsp.ab.clear";
    /// `dsp.plugins.list`
    pub const DSP_PLUGINS_LIST: &str = "dsp.plugins.list";
    /// `dsp.plugins.params`
    pub const DSP_PLUGINS_PARAMS: &str = "dsp.plugins.params";

    /// `profile.list`
    pub const PROFILE_LIST: &str = "profile.list";
    /// `profile.create`
    pub const PROFILE_CREATE: &str = "profile.create";
    /// `profile.load`
    pub const PROFILE_LOAD: &str = "profile.load";
    /// `profile.save`
    pub const PROFILE_SAVE: &str = "profile.save";
    /// `profile.delete`
    pub const PROFILE_DELETE: &str = "profile.delete";
    /// `profile.leases.acquire`
    pub const PROFILE_LEASES_ACQUIRE: &str = "profile.leases.acquire";
    /// `profile.leases.heartbeat`
    pub const PROFILE_LEASES_HEARTBEAT: &str = "profile.leases.heartbeat";
    /// `profile.leases.release`
    pub const PROFILE_LEASES_RELEASE: &str = "profile.leases.release";
    /// `profile.leases.list`
    pub const PROFILE_LEASES_LIST: &str = "profile.leases.list";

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

    /// `plugins.list`
    pub const PLUGINS_LIST: &str = "plugins.list";
    /// `plugins.status`
    pub const PLUGINS_STATUS: &str = "plugins.status";
    /// `plugins.enable`
    pub const PLUGINS_ENABLE: &str = "plugins.enable";
    /// `plugins.disable`
    pub const PLUGINS_DISABLE: &str = "plugins.disable";
    /// `plugins.reload`
    pub const PLUGINS_RELOAD: &str = "plugins.reload";
    /// `plugins.logs`
    pub const PLUGINS_LOGS: &str = "plugins.logs";

    /// `scripts.list`
    pub const SCRIPTS_LIST: &str = "scripts.list";
    /// `scripts.reload`
    pub const SCRIPTS_RELOAD: &str = "scripts.reload";
    /// `scripts.check`
    pub const SCRIPTS_CHECK: &str = "scripts.check";
    /// `scripts.types`
    pub const SCRIPTS_TYPES: &str = "scripts.types";

    /// `midi.state`
    pub const MIDI_STATE: &str = "midi.state";
    /// `midi.set_port_enabled`
    pub const MIDI_SET_PORT_ENABLED: &str = "midi.set_port_enabled";
    /// `midi.add_binding`
    pub const MIDI_ADD_BINDING: &str = "midi.add_binding";
    /// `midi.update_binding`
    pub const MIDI_UPDATE_BINDING: &str = "midi.update_binding";
    /// `midi.remove_binding`
    pub const MIDI_REMOVE_BINDING: &str = "midi.remove_binding";
    /// `midi.learn_start`
    pub const MIDI_LEARN_START: &str = "midi.learn_start";
    /// `midi.learn_cancel`
    pub const MIDI_LEARN_CANCEL: &str = "midi.learn_cancel";
    /// `midi.set_config`
    pub const MIDI_SET_CONFIG: &str = "midi.set_config";
    /// `midi.load_preset`
    pub const MIDI_LOAD_PRESET: &str = "midi.load_preset";
    /// `midi.save_surface`
    pub const MIDI_SAVE_SURFACE: &str = "midi.save_surface";
    /// `midi.remove_surface`
    pub const MIDI_REMOVE_SURFACE: &str = "midi.remove_surface";
    /// `midi.capture_start`
    pub const MIDI_CAPTURE_START: &str = "midi.capture_start";
    /// `midi.capture_cancel`
    pub const MIDI_CAPTURE_CANCEL: &str = "midi.capture_cancel";
    /// `midi.assign_controls`
    pub const MIDI_ASSIGN_CONTROLS: &str = "midi.assign_controls";
    /// `midi.export_surface`
    pub const MIDI_EXPORT_SURFACE: &str = "midi.export_surface";
    /// `midi.import_surface`
    pub const MIDI_IMPORT_SURFACE: &str = "midi.import_surface";

    /// `services.register`
    pub const SERVICES_REGISTER: &str = "services.register";
    /// `services.heartbeat`
    pub const SERVICES_HEARTBEAT: &str = "services.heartbeat";
    /// `services.unregister`
    pub const SERVICES_UNREGISTER: &str = "services.unregister";
    /// `services.list`
    pub const SERVICES_LIST: &str = "services.list";
    /// `services.publish_event`
    pub const SERVICES_PUBLISH_EVENT: &str = "services.publish_event";

    /// `config.get`
    pub const CONFIG_GET: &str = "config.get";
    /// `config.update`
    pub const CONFIG_UPDATE: &str = "config.update";
    /// `config.export`
    pub const CONFIG_EXPORT: &str = "config.export";
    /// `config.import`
    pub const CONFIG_IMPORT: &str = "config.import";
    /// `config.export_profile`
    pub const CONFIG_EXPORT_PROFILE: &str = "config.export_profile";
    /// `config.import_profile`
    pub const CONFIG_IMPORT_PROFILE: &str = "config.import_profile";
    /// `config.easyeffects.discover`
    pub const CONFIG_EASYEFFECTS_DISCOVER: &str = "config.easyeffects.discover";
    /// `config.easyeffects.import_preset`
    pub const CONFIG_EASYEFFECTS_IMPORT_PRESET: &str = "config.easyeffects.import_preset";
    /// `config.easyeffects.migrate`
    pub const CONFIG_EASYEFFECTS_MIGRATE: &str = "config.easyeffects.migrate";

    /// `devices.list`
    pub const DEVICES_LIST: &str = "devices.list";
    /// `devices.set`
    pub const DEVICES_SET: &str = "devices.set";
    /// `devices.remove`
    pub const DEVICES_REMOVE: &str = "devices.remove";
    /// `devices.profiles.list`
    pub const DEVICES_PROFILES_LIST: &str = "devices.profiles.list";
    /// `devices.profiles.set`
    pub const DEVICES_PROFILES_SET: &str = "devices.profiles.set";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ClientSource, Decibels, LinkId, NodeId, Revision};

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
                channel: EqChannel::Both,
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
