//! Typed RPC convenience wrappers on [`KlangClient`] for all protocol namespaces.

use klang_protocol::{
    AcquireProfileLeaseParams, AddEffectParams, AddMidiBindingParams, AddPatchbayRuleParams,
    AddRuleParams, AppStreamInfo, AssignAppParams, AssignMidiControlsParams,
    AudioDeviceProfilesInfo, AudioStatus, BatchParams, ChainPresetNameParams, ChainPresetSummary,
    CreateProfileParams, CreateVirtualParams, DaemonInfo, DaemonSnapshot, DeleteVirtualParams,
    DeviceBindingInfo, DiscoverEasyEffectsParams, DspPluginInfo, DspPluginParamInfo,
    DspPluginParamsRequest, DspSlot, EasyEffectsDiscoveryResult, EventTopic, GlobalSettings,
    HistoryEntry, ImportAutoEqParams, ImportEasyEffectsPresetParams, ImportEasyEffectsPresetResult,
    ImportProfileParams, LinkInfo, LinkParams, ListNodesParams, ListPortsParams, ListPresetsParams,
    LoadChainPresetParams, LoadMidiPresetParams, LoadPresetParams, MidiBinding,
    MidiBindingIdParams, MidiState, MidiSurface, MidiSurfaceFile, MidiSurfaceIdParams,
    MigrateEasyEffectsParams, MigrateEasyEffectsResult, NodeInfo, PatchbayRule, PluginIdParams,
    PluginInfo, PluginLogsParams, PluginLogsResult, PortInfo, ProfileLeaseInfo,
    ProfileLeaseTokenParams, ProfileNameParams, ProfileSummary, ProtocolSchema,
    PublishServiceEventParams, RegisterServiceParams, RegisteredServiceResult,
    RemoveDeviceBindingParams, RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams,
    RestartResult, RoutingRule, SaveChainPresetParams, SavePresetParams, ScriptCheckParams,
    ScriptCheckResult, ScriptInfo, ScriptTypesResult, ServiceHeartbeatResult, ServiceInfo,
    ServiceLeaseParams, SetBypassParams, SetClockParams, SetDefaultParams, SetDeviceBindingParams,
    SetDeviceProfileParams, SetGainParams, SetMidiConfigParams, SetMidiPortParams,
    SetNodeVolumeParams, SetPanParams, SetSendParams, SettingsExportResult, SettingsImportParams,
    SettingsImportResult, StartMidiCaptureParams, StartMidiLearnParams, SubscribeParams,
    SystemMetrics, TargetNodeParams, ToggleTargetParams, UndoRedoParams, UnlinkParams,
    UpdateEffectParams, UpdateGlobalSettingsParams, UpdateVirtualParams, VirtualNodeInfo,
    methods::method,
};

use crate::control::KlangClient;
use crate::error::Result;

macro_rules! rpc_methods {
    (
        $(
            $(#[$meta:meta])*
            $vis:vis async fn $name:ident(&self) -> Result<$ret:ty> => $method:expr;
        )*
    ) => {
        $(
            $(#[$meta])*
            ///
            /// # Errors
            /// Returns [`crate::ClientError`] if the RPC fails.
            $vis async fn $name(&self) -> Result<$ret> {
                self.call_no_params($method).await
            }
        )*
    };
}

macro_rules! rpc_param_methods {
    (
        $(
            $(#[$meta:meta])*
            $vis:vis async fn $name:ident(&self, params: &$params:ty) -> Result<$ret:ty> => $method:expr;
        )*
    ) => {
        $(
            $(#[$meta])*
            ///
            /// # Errors
            /// Returns [`crate::ClientError`] if the RPC fails.
            $vis async fn $name(&self, params: &$params) -> Result<$ret> {
                self.call($method, params).await
            }
        )*
    };
}

macro_rules! rpc_void_methods {
    (
        $(
            $(#[$meta:meta])*
            $vis:vis async fn $name:ident(&self, params: &$params:ty) -> Result<()> => $method:expr;
        )*
    ) => {
        $(
            $(#[$meta])*
            ///
            /// # Errors
            /// Returns [`crate::ClientError`] if the RPC fails.
            $vis async fn $name(&self, params: &$params) -> Result<()> {
                self.call_void($method, params).await
            }
        )*
    };
}

impl KlangClient {
    rpc_methods! {
        /// Queries `system.status`.
        pub async fn status(&self) -> Result<AudioStatus> => method::SYSTEM_STATUS;
        /// Queries `system.info`.
        pub async fn daemon_info(&self) -> Result<DaemonInfo> => method::SYSTEM_INFO;
        /// Queries `system.metrics`.
        pub async fn system_metrics(&self) -> Result<SystemMetrics> => method::SYSTEM_METRICS;
        /// Invokes `system.restart` (the daemon disconnects right after replying).
        pub async fn restart_daemon(&self) -> Result<RestartResult> => method::SYSTEM_RESTART;
        /// Queries `system.snapshot`.
        pub async fn snapshot(&self) -> Result<DaemonSnapshot> => method::SYSTEM_SNAPSHOT;
        /// Queries `system.schema`.
        pub async fn schema(&self) -> Result<ProtocolSchema> => method::SYSTEM_SCHEMA;
        /// Queries `graph.list_links`.
        pub async fn list_links(&self) -> Result<Vec<LinkInfo>> => method::GRAPH_LIST_LINKS;
        /// Queries `virtual.list`.
        pub async fn list_virtual(&self) -> Result<Vec<VirtualNodeInfo>> => method::VIRTUAL_LIST;
        /// Queries `route.list_apps`.
        pub async fn list_apps(&self) -> Result<Vec<AppStreamInfo>> => method::ROUTE_LIST_APPS;
        /// Queries `route.rules.list`.
        pub async fn list_rules(&self) -> Result<Vec<RoutingRule>> => method::ROUTE_RULES_LIST;
        /// Queries `route.patchbay.list`.
        pub async fn list_patchbay_rules(&self) -> Result<Vec<PatchbayRule>> => method::ROUTE_PATCHBAY_LIST;
        /// Queries `profile.list`.
        pub async fn list_profiles(&self) -> Result<Vec<ProfileSummary>> => method::PROFILE_LIST;
        /// Queries `history.list`.
        pub async fn history(&self) -> Result<Vec<HistoryEntry>> => method::HISTORY_LIST;
        /// Queries `plugins.list`.
        pub async fn list_plugins(&self) -> Result<Vec<PluginInfo>> => method::PLUGINS_LIST;
        /// Queries `scripts.list`.
        pub async fn list_scripts(&self) -> Result<Vec<ScriptInfo>> => method::SCRIPTS_LIST;
        /// Invokes `scripts.reload`.
        pub async fn reload_scripts(&self) -> Result<Vec<ScriptInfo>> => method::SCRIPTS_RELOAD;
        /// Queries `scripts.types`.
        pub async fn script_types(&self) -> Result<ScriptTypesResult> => method::SCRIPTS_TYPES;
        /// Queries `dsp.plugins.list`.
        pub async fn list_dsp_plugins(&self) -> Result<Vec<DspPluginInfo>> => method::DSP_PLUGINS_LIST;
        /// Queries `midi.state`.
        pub async fn midi_state(&self) -> Result<MidiState> => method::MIDI_STATE;
        /// Invokes `midi.learn_cancel`.
        pub async fn cancel_midi_learn(&self) -> Result<MidiState> => method::MIDI_LEARN_CANCEL;
        /// Invokes `midi.capture_cancel`.
        pub async fn cancel_midi_capture(&self) -> Result<MidiState> => method::MIDI_CAPTURE_CANCEL;
        /// Queries `services.list`.
        pub async fn list_services(&self) -> Result<Vec<ServiceInfo>> => method::SERVICES_LIST;
        /// Queries `config.get`.
        pub async fn get_config(&self) -> Result<GlobalSettings> => method::CONFIG_GET;
        /// Queries `config.export`.
        pub async fn export_settings(&self) -> Result<SettingsExportResult> => method::CONFIG_EXPORT;
        /// Queries `devices.list`.
        pub async fn list_devices(&self) -> Result<Vec<DeviceBindingInfo>> => method::DEVICES_LIST;
        /// Queries `devices.profiles.list`.
        pub async fn list_device_profiles(&self) -> Result<Vec<AudioDeviceProfilesInfo>> => method::DEVICES_PROFILES_LIST;
        /// Queries `dsp.chains.list`.
        pub async fn list_chain_presets(&self) -> Result<Vec<ChainPresetSummary>> => method::DSP_CHAINS_LIST;
        /// Queries `profile.leases.list`.
        pub async fn list_profile_leases(&self) -> Result<Vec<ProfileLeaseInfo>> => method::PROFILE_LEASES_LIST;
    }

    rpc_param_methods! {
        /// Invokes `profile.leases.acquire`.
        pub async fn acquire_profile_lease(&self, params: &AcquireProfileLeaseParams) -> Result<ProfileLeaseInfo> => method::PROFILE_LEASES_ACQUIRE;
        /// Invokes `profile.leases.heartbeat`.
        pub async fn heartbeat_profile_lease(&self, params: &ProfileLeaseTokenParams) -> Result<ProfileLeaseInfo> => method::PROFILE_LEASES_HEARTBEAT;
        /// Invokes `dsp.chains.save`.
        pub async fn save_chain_preset(&self, params: &SaveChainPresetParams) -> Result<ChainPresetSummary> => method::DSP_CHAINS_SAVE;
        /// Invokes `dsp.chains.load`.
        pub async fn load_chain_preset(&self, params: &LoadChainPresetParams) -> Result<Vec<DspSlot>> => method::DSP_CHAINS_LOAD;
        /// Invokes `system.set_clock`.
        pub async fn set_clock(&self, params: &SetClockParams) -> Result<AudioStatus> => method::SYSTEM_SET_CLOCK;
        /// Queries `dsp.plugins.params`.
        pub async fn dsp_plugin_params(&self, params: &DspPluginParamsRequest) -> Result<Vec<DspPluginParamInfo>> => method::DSP_PLUGINS_PARAMS;
        /// Invokes `scripts.check`.
        pub async fn check_script(&self, params: &ScriptCheckParams) -> Result<ScriptCheckResult> => method::SCRIPTS_CHECK;
        /// Queries `plugins.status`.
        pub async fn plugin_status(&self, params: &PluginIdParams) -> Result<PluginInfo> => method::PLUGINS_STATUS;
        /// Invokes `plugins.enable`.
        pub async fn enable_plugin(&self, params: &PluginIdParams) -> Result<PluginInfo> => method::PLUGINS_ENABLE;
        /// Invokes `plugins.disable`.
        pub async fn disable_plugin(&self, params: &PluginIdParams) -> Result<PluginInfo> => method::PLUGINS_DISABLE;
        /// Invokes `plugins.reload`.
        pub async fn reload_plugin(&self, params: &PluginIdParams) -> Result<PluginInfo> => method::PLUGINS_RELOAD;
        /// Queries `plugins.logs`.
        pub async fn plugin_logs(&self, params: &PluginLogsParams) -> Result<PluginLogsResult> => method::PLUGINS_LOGS;
        /// Queries `graph.list_nodes`.
        pub async fn list_nodes(&self, params: &ListNodesParams) -> Result<Vec<NodeInfo>> => method::GRAPH_LIST_NODES;
        /// Queries `graph.list_ports`.
        pub async fn list_ports(&self, params: &ListPortsParams) -> Result<Vec<PortInfo>> => method::GRAPH_LIST_PORTS;
        /// Invokes `graph.link`.
        pub async fn link(&self, params: &LinkParams) -> Result<Vec<LinkInfo>> => method::GRAPH_LINK;
        /// Invokes `virtual.create`.
        pub async fn create_virtual(&self, params: &CreateVirtualParams) -> Result<VirtualNodeInfo> => method::VIRTUAL_CREATE;
        /// Invokes `virtual.update`.
        pub async fn update_virtual(&self, params: &UpdateVirtualParams) -> Result<VirtualNodeInfo> => method::VIRTUAL_UPDATE;
        /// Invokes `route.rules.add`.
        pub async fn add_rule(&self, params: &AddRuleParams) -> Result<RoutingRule> => method::ROUTE_RULES_ADD;
        /// Invokes `route.patchbay.add`.
        pub async fn add_patchbay_rule(&self, params: &AddPatchbayRuleParams) -> Result<PatchbayRule> => method::ROUTE_PATCHBAY_ADD;
        /// Queries `dsp.get_chain`.
        pub async fn get_dsp_chain(&self, params: &TargetNodeParams) -> Result<Vec<DspSlot>> => method::DSP_GET_CHAIN;
        /// Invokes `dsp.add_effect`.
        pub async fn add_effect(&self, params: &AddEffectParams) -> Result<DspSlot> => method::DSP_ADD_EFFECT;
        /// Invokes `dsp.update_effect`.
        pub async fn update_effect(&self, params: &UpdateEffectParams) -> Result<DspSlot> => method::DSP_UPDATE_EFFECT;
        /// Invokes `dsp.import_autoeq`.
        pub async fn import_autoeq(&self, params: &ImportAutoEqParams) -> Result<DspSlot> => method::DSP_IMPORT_AUTOEQ;
        /// Invokes `dsp.export_autoeq`.
        pub async fn export_autoeq(&self, params: &TargetNodeParams) -> Result<String> => method::DSP_EXPORT_AUTOEQ;
        /// Queries `dsp.presets.list`.
        pub async fn list_presets(&self, params: &ListPresetsParams) -> Result<Vec<String>> => method::DSP_PRESETS_LIST;
        /// Invokes `history.batch`.
        pub async fn batch(&self, params: &BatchParams) -> Result<HistoryEntry> => method::HISTORY_BATCH;
        /// Invokes `history.undo`.
        pub async fn undo(&self, params: &UndoRedoParams) -> Result<Vec<HistoryEntry>> => method::HISTORY_UNDO;
        /// Invokes `history.redo`.
        pub async fn redo(&self, params: &UndoRedoParams) -> Result<Vec<HistoryEntry>> => method::HISTORY_REDO;
        /// Invokes `midi.set_port_enabled`.
        pub async fn set_midi_port_enabled(&self, params: &SetMidiPortParams) -> Result<MidiState> => method::MIDI_SET_PORT_ENABLED;
        /// Invokes `midi.add_binding`.
        pub async fn add_midi_binding(&self, params: &AddMidiBindingParams) -> Result<MidiBinding> => method::MIDI_ADD_BINDING;
        /// Invokes `midi.update_binding`.
        pub async fn update_midi_binding(&self, params: &MidiBinding) -> Result<MidiBinding> => method::MIDI_UPDATE_BINDING;
        /// Invokes `midi.learn_start`.
        pub async fn start_midi_learn(&self, params: &StartMidiLearnParams) -> Result<MidiState> => method::MIDI_LEARN_START;
        /// Invokes `midi.set_config`.
        pub async fn set_midi_config(&self, params: &SetMidiConfigParams) -> Result<MidiState> => method::MIDI_SET_CONFIG;
        /// Invokes `midi.load_preset`.
        pub async fn load_midi_preset(&self, params: &LoadMidiPresetParams) -> Result<MidiState> => method::MIDI_LOAD_PRESET;
        /// Invokes `midi.save_surface`.
        pub async fn save_midi_surface(&self, params: &MidiSurface) -> Result<MidiState> => method::MIDI_SAVE_SURFACE;
        /// Invokes `midi.remove_surface`.
        pub async fn remove_midi_surface(&self, params: &MidiSurfaceIdParams) -> Result<MidiState> => method::MIDI_REMOVE_SURFACE;
        /// Invokes `midi.capture_start`.
        pub async fn start_midi_capture(&self, params: &StartMidiCaptureParams) -> Result<MidiState> => method::MIDI_CAPTURE_START;
        /// Invokes `midi.assign_controls`.
        pub async fn assign_midi_controls(&self, params: &AssignMidiControlsParams) -> Result<MidiState> => method::MIDI_ASSIGN_CONTROLS;
        /// Invokes `midi.export_surface`.
        pub async fn export_midi_surface(&self, params: &MidiSurfaceIdParams) -> Result<MidiSurfaceFile> => method::MIDI_EXPORT_SURFACE;
        /// Invokes `midi.import_surface`.
        pub async fn import_midi_surface(&self, params: &MidiSurfaceFile) -> Result<MidiState> => method::MIDI_IMPORT_SURFACE;
        /// Invokes `services.register`.
        pub async fn register_service_raw(&self, params: &RegisterServiceParams) -> Result<RegisteredServiceResult> => method::SERVICES_REGISTER;
        /// Invokes `services.heartbeat`.
        pub async fn heartbeat_service(&self, params: &ServiceLeaseParams) -> Result<ServiceHeartbeatResult> => method::SERVICES_HEARTBEAT;
        /// Invokes `profile.create`.
        pub async fn create_profile(&self, params: &CreateProfileParams) -> Result<ProfileSummary> => method::PROFILE_CREATE;
        /// Invokes `config.update`.
        pub async fn update_config(&self, params: &UpdateGlobalSettingsParams) -> Result<GlobalSettings> => method::CONFIG_UPDATE;
        /// Invokes `config.import`.
        pub async fn import_settings(&self, params: &SettingsImportParams) -> Result<SettingsImportResult> => method::CONFIG_IMPORT;
        /// Queries `config.export_profile`.
        pub async fn export_profile(&self, params: &ProfileNameParams) -> Result<String> => method::CONFIG_EXPORT_PROFILE;
        /// Invokes `config.import_profile`.
        pub async fn import_profile(&self, params: &ImportProfileParams) -> Result<ProfileSummary> => method::CONFIG_IMPORT_PROFILE;
        /// Queries `config.easyeffects.discover`.
        pub async fn discover_easyeffects(&self, params: &DiscoverEasyEffectsParams) -> Result<EasyEffectsDiscoveryResult> => method::CONFIG_EASYEFFECTS_DISCOVER;
        /// Invokes `config.easyeffects.import_preset`.
        pub async fn import_easyeffects_preset(&self, params: &ImportEasyEffectsPresetParams) -> Result<ImportEasyEffectsPresetResult> => method::CONFIG_EASYEFFECTS_IMPORT_PRESET;
        /// Invokes `config.easyeffects.migrate`.
        pub async fn migrate_easyeffects(&self, params: &MigrateEasyEffectsParams) -> Result<MigrateEasyEffectsResult> => method::CONFIG_EASYEFFECTS_MIGRATE;
        /// Invokes `dsp.ab.swap`.
        pub async fn ab_swap(&self, params: &TargetNodeParams) -> Result<Vec<DspSlot>> => method::DSP_AB_SWAP;
        /// Invokes `devices.set`.
        pub async fn set_device_binding(&self, params: &SetDeviceBindingParams) -> Result<DeviceBindingInfo> => method::DEVICES_SET;
    }

    rpc_void_methods! {
        /// Invokes `profile.leases.release`.
        pub async fn release_profile_lease(&self, params: &ProfileLeaseTokenParams) -> Result<()> => method::PROFILE_LEASES_RELEASE;
        /// Invokes `dsp.ab.store`.
        pub async fn ab_store(&self, params: &TargetNodeParams) -> Result<()> => method::DSP_AB_STORE;
        /// Invokes `dsp.ab.clear`.
        pub async fn ab_clear(&self, params: &TargetNodeParams) -> Result<()> => method::DSP_AB_CLEAR;
        /// Invokes `dsp.chains.delete`.
        pub async fn delete_chain_preset(&self, params: &ChainPresetNameParams) -> Result<()> => method::DSP_CHAINS_DELETE;
        /// Invokes `graph.unlink`.
        pub async fn unlink(&self, params: &UnlinkParams) -> Result<()> => method::GRAPH_UNLINK;
        /// Invokes `graph.set_default`.
        pub async fn set_default(&self, params: &SetDefaultParams) -> Result<()> => method::GRAPH_SET_DEFAULT;
        /// Invokes `graph.set_node_volume`.
        pub async fn set_node_volume(&self, params: &SetNodeVolumeParams) -> Result<()> => method::GRAPH_SET_NODE_VOLUME;
        /// Invokes `virtual.delete`.
        pub async fn delete_virtual(&self, params: &DeleteVirtualParams) -> Result<()> => method::VIRTUAL_DELETE;
        /// Invokes `route.assign_app`.
        pub async fn assign_app(&self, params: &AssignAppParams) -> Result<()> => method::ROUTE_ASSIGN_APP;
        /// Invokes `route.rules.remove`.
        pub async fn remove_rule(&self, params: &RemoveRuleParams) -> Result<()> => method::ROUTE_RULES_REMOVE;
        /// Invokes `route.patchbay.remove`.
        pub async fn remove_patchbay_rule(&self, params: &RemoveRuleParams) -> Result<()> => method::ROUTE_PATCHBAY_REMOVE;
        /// Invokes `mixer.set_gain`.
        pub async fn set_gain(&self, params: &SetGainParams) -> Result<()> => method::MIXER_SET_GAIN;
        /// Invokes `mixer.set_pan`.
        pub async fn set_pan(&self, params: &SetPanParams) -> Result<()> => method::MIXER_SET_PAN;
        /// Invokes `mixer.set_mute`.
        pub async fn set_mute(&self, params: &ToggleTargetParams) -> Result<()> => method::MIXER_SET_MUTE;
        /// Invokes `mixer.set_solo`.
        pub async fn set_solo(&self, params: &ToggleTargetParams) -> Result<()> => method::MIXER_SET_SOLO;
        /// Invokes `mixer.set_mono`.
        pub async fn set_mono(&self, params: &ToggleTargetParams) -> Result<()> => method::MIXER_SET_MONO;
        /// Invokes `mixer.set_send`.
        pub async fn set_send(&self, params: &SetSendParams) -> Result<()> => method::MIXER_SET_SEND;
        /// Invokes `dsp.set_bypass`.
        pub async fn set_bypass(&self, params: &SetBypassParams) -> Result<()> => method::DSP_SET_BYPASS;
        /// Invokes `dsp.reorder`.
        pub async fn reorder_effects(&self, params: &ReorderEffectsParams) -> Result<()> => method::DSP_REORDER;
        /// Invokes `dsp.remove_effect`.
        pub async fn remove_effect(&self, params: &RemoveEffectParams) -> Result<()> => method::DSP_REMOVE_EFFECT;
        /// Invokes `dsp.presets.load`.
        pub async fn load_preset(&self, params: &LoadPresetParams) -> Result<()> => method::DSP_PRESETS_LOAD;
        /// Invokes `dsp.presets.save`.
        pub async fn save_preset(&self, params: &SavePresetParams) -> Result<()> => method::DSP_PRESETS_SAVE;
        /// Invokes `profile.load`.
        pub async fn load_profile(&self, params: &ProfileNameParams) -> Result<()> => method::PROFILE_LOAD;
        /// Invokes `profile.save`.
        pub async fn save_profile(&self, params: &ProfileNameParams) -> Result<()> => method::PROFILE_SAVE;
        /// Invokes `profile.delete`.
        pub async fn delete_profile(&self, params: &ProfileNameParams) -> Result<()> => method::PROFILE_DELETE;
        /// Invokes `midi.remove_binding`.
        pub async fn remove_midi_binding(&self, params: &MidiBindingIdParams) -> Result<()> => method::MIDI_REMOVE_BINDING;
        /// Invokes `services.unregister`.
        pub async fn unregister_service(&self, params: &ServiceLeaseParams) -> Result<()> => method::SERVICES_UNREGISTER;
        /// Invokes `services.publish_event`.
        pub async fn publish_service_event(&self, params: &PublishServiceEventParams) -> Result<()> => method::SERVICES_PUBLISH_EVENT;
        /// Invokes `devices.remove`.
        pub async fn remove_device_binding(&self, params: &RemoveDeviceBindingParams) -> Result<()> => method::DEVICES_REMOVE;
        /// Invokes `devices.profiles.set`.
        pub async fn set_device_profile(&self, params: &SetDeviceProfileParams) -> Result<()> => method::DEVICES_PROFILES_SET;
    }

    /// Subscribes to `events.notify` push deltas for `topics`.
    ///
    /// # Errors
    /// Returns [`crate::ClientError`] if the RPC fails.
    pub async fn subscribe(&self, topics: Vec<EventTopic>) -> Result<()> {
        self.call_void(method::EVENTS_SUBSCRIBE, &SubscribeParams { topics })
            .await
    }

    /// Unsubscribes from `events.notify` push deltas for `topics`.
    ///
    /// # Errors
    /// Returns [`crate::ClientError`] if the RPC fails.
    pub async fn unsubscribe(&self, topics: Vec<EventTopic>) -> Result<()> {
        self.call_void(method::EVENTS_UNSUBSCRIBE, &SubscribeParams { topics })
            .await
    }
}
