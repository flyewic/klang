//! JSON-RPC method routing split by protocol namespace.

use klang_config::{ChainPresetConfig, EffectPresetConfig, ProfileConfig, validate_slug};
use klang_protocol::{
    AcquireProfileLeaseParams, AddEffectParams, AddRuleParams, AssignAppParams, BatchParams,
    ChainPresetNameParams, ChainPresetSummary, ClientSource, CreateProfileParams,
    CreateVirtualParams, DEFAULT_PROFILE_LEASE_TTL_SECS, Decibels, DeleteVirtualParams,
    DspEffectParams, EventNotification, EventTopic, HelloParams, HelloResult, ImportAutoEqParams,
    LinkInfo, LinkParams, ListNodesParams, ListPortsParams, ListPresetsParams,
    LoadChainPresetParams, LoadPresetParams, MAX_PROFILE_LEASE_TTL_SECS,
    MIN_PROFILE_LEASE_TTL_SECS, NodeId, NodeInfo, PROTOCOL_VERSION, PortDirection, PortInfo,
    ProfileLeaseInfo, ProfileLeaseTokenParams, ProfileNameParams, ProfileSummary,
    RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams, RpcError, RpcErrorCode,
    SaveChainPresetParams, SavePresetParams, SetBypassParams, SetClockParams, SetDefaultParams,
    SetGainParams, SetNodeVolumeParams, SetPanParams, SetSendParams, TargetNodeParams,
    ToggleTargetParams, UndoRedoParams, UnlinkParams, UpdateEffectParams, UpdateVirtualParams,
    methods::method, protocol_is_compatible, protocol_schema,
};
use klang_pw::{
    LinkId as PwLinkId, NodeId as PwNodeId, PortDirection as PwPortDirection, PortId as PwPortId,
};
use serde_json::Value;

use super::autoeq::format_autoeq;
use super::convert::{
    apply_toggle, build_port_counts, convert_link, convert_virtual_kind, dsp_effect_to_table,
    dsp_slot_from_config, dsp_slot_to_config, make_event, map_cfg_err, map_pw_err,
    parse_optional_params, parse_params, to_ok, validate_dsp_effect,
};
use super::{GainCeilingPolicy, KlangEngine, ProfileLease};
use crate::state::{EngineState, ProfileDiskOp};

type RpcResult = Result<(Value, Vec<EventNotification>), RpcError>;

impl KlangEngine {
    pub(super) fn dispatch_method(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        if let Some(prefix) = method_name.split('.').next() {
            match prefix {
                "system" => return self.dispatch_system(source, method_name, params),
                "graph" => return self.dispatch_graph(source, method_name, params),
                "virtual" => return self.dispatch_virtual(source, method_name, params),
                "route" => return self.dispatch_route(source, method_name, params),
                "mixer" => return self.dispatch_mixer(source, method_name, params),
                "dsp" => return self.dispatch_dsp(source, method_name, params),
                "profile" => return self.dispatch_profile(source, method_name, params),
                "history" => return self.dispatch_history(source, method_name, params),
                "config" => return self.dispatch_config(source, method_name, params),
                "devices" => return self.dispatch_devices(source, method_name, params),
                _ => {}
            }
        }
        unknown_method(method_name)
    }

    fn dispatch_system(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::SYSTEM_HELLO => {
                let hello: HelloParams = parse_params(params)?;
                check_protocol_compatible(&hello.protocol)?;
                let mut caps = vec!["history.undo".to_owned(), "telemetry.v1".to_owned()];
                if self.backend.is_live() {
                    caps.push("pipewire.live".to_owned());
                }
                to_ok(
                    &HelloResult {
                        protocol: PROTOCOL_VERSION.to_owned(),
                        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
                        revision: self.revision,
                        capabilities: caps,
                    },
                    Vec::new(),
                )
            }
            method::SYSTEM_STATUS => to_ok(&self.build_status()?, Vec::new()),
            method::SYSTEM_SCHEMA => to_ok(&protocol_schema(), Vec::new()),
            method::SYSTEM_SNAPSHOT => to_ok(&self.build_snapshot()?, Vec::new()),
            method::SYSTEM_SET_CLOCK => {
                let p: SetClockParams = parse_params(params)?;
                self.handle_system_set_clock(source, &p)
            }
            _ => unknown_method(method_name),
        }
    }

    fn handle_system_set_clock(&mut self, source: ClientSource, p: &SetClockParams) -> RpcResult {
        if p.sample_rate.is_none() && p.quantum.is_none() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "system.set_clock requires sample_rate and/or quantum",
            ));
        }
        if let Some(rate) = p.sample_rate
            && rate != 0
            && !(8_000..=384_000).contains(&rate)
        {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("sample_rate must be 0 (auto) or in 8000..=384000, got {rate}"),
            ));
        }
        if let Some(q) = p.quantum
            && q != 0
            && !(16..=8_192).contains(&q)
        {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("quantum must be 0 (auto) or in 16..=8192, got {q}"),
            ));
        }
        self.backend
            .set_clock(p.sample_rate, p.quantum)
            .map_err(map_pw_err)?;
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        self.refresh_dsp_frame_config_from(&snap);
        let mut events =
            self.sync_virtual_dsp_nodes_at_snapshot(std::time::Instant::now(), Some(&snap));
        self.sync_device_dsp_with_snapshot(&snap);
        let rev = self.bump_revision();
        let status = self.build_status_from_snap(&snap);
        let evt = make_event(
            rev,
            EventTopic::Status,
            source,
            serde_json::to_value(&status).unwrap_or(Value::Null),
        );
        events.push(evt);
        to_ok(&status, events)
    }

    fn dispatch_graph(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::GRAPH_LIST_NODES => {
                let filter: ListNodesParams = parse_optional_params(params)?;
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let port_counts = build_port_counts(&snap.ports);
                let effective_chains = self.effective_device_chains(&snap);
                let mut nodes: Vec<NodeInfo> = snap
                    .nodes
                    .iter()
                    .map(|n| Self::node_info(n, &port_counts, &effective_chains))
                    .collect();
                if let Some(kind) = filter.kind {
                    nodes.retain(|n| n.kind == kind);
                }
                if filter.klang_managed_only == Some(true) {
                    nodes.retain(|n| n.klang_managed);
                }
                to_ok(&nodes, Vec::new())
            }
            method::GRAPH_LIST_PORTS => {
                let filter: ListPortsParams = parse_optional_params(params)?;
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let ports: Vec<PortInfo> = snap
                    .ports
                    .iter()
                    .filter(|p| filter.node_id.is_none_or(|id| id.0 == p.node_id.0))
                    .map(|p| PortInfo {
                        id: klang_protocol::PortId(p.id.0),
                        node_id: NodeId(p.node_id.0),
                        name: p.name.clone(),
                        direction: match p.direction {
                            PwPortDirection::Input => PortDirection::Input,
                            PwPortDirection::Output => PortDirection::Output,
                        },
                        channel: p.channel.clone(),
                    })
                    .collect();
                to_ok(&ports, Vec::new())
            }
            method::GRAPH_LIST_LINKS => {
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let links: Vec<LinkInfo> = snap.links.iter().map(convert_link).collect();
                to_ok(&links, Vec::new())
            }
            method::GRAPH_LINK => self.handle_graph_link(source, &parse_params(params)?),
            method::GRAPH_UNLINK => self.handle_graph_unlink(source, &parse_params(params)?),
            method::GRAPH_SET_DEFAULT => {
                let p: SetDefaultParams = parse_params(params)?;
                self.backend
                    .set_default_node(convert_virtual_kind(p.kind), PwNodeId(p.node_id.0))
                    .map_err(map_pw_err)?;
                let rev = self.bump_revision();
                Ok((
                    Value::Null,
                    vec![make_event(
                        rev,
                        EventTopic::Graph,
                        source,
                        serde_json::json!({ "default_node": p.node_id }),
                    )],
                ))
            }
            method::GRAPH_SET_NODE_VOLUME => {
                self.handle_graph_set_node_volume(source, parse_params(params)?)
            }
            _ => unknown_method(method_name),
        }
    }

    fn handle_graph_link(&mut self, source: ClientSource, p: &LinkParams) -> RpcResult {
        let ids = if p.port_pairs.is_empty() {
            self.backend
                .link_nodes(PwNodeId(p.output_node.0), PwNodeId(p.input_node.0))
                .map_err(map_pw_err)?
        } else {
            let pairs: Vec<(PwPortId, PwPortId)> = p
                .port_pairs
                .iter()
                .map(|pair| (PwPortId(pair.output_port.0), PwPortId(pair.input_port.0)))
                .collect();
            self.backend
                .link_ports(PwNodeId(p.output_node.0), PwNodeId(p.input_node.0), &pairs)
                .map_err(map_pw_err)?
        };
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let created: Vec<LinkInfo> = snap
            .links
            .iter()
            .filter(|l| ids.contains(&l.id))
            .map(convert_link)
            .collect();
        let rev = self.bump_revision();
        let evt = make_event(
            rev,
            EventTopic::Graph,
            source,
            serde_json::json!({ "linked": created }),
        );
        to_ok(&created, vec![evt])
    }

    fn handle_graph_unlink(&mut self, source: ClientSource, p: &UnlinkParams) -> RpcResult {
        match *p {
            UnlinkParams::ById { link_id } => self
                .backend
                .destroy_link(PwLinkId(link_id.0))
                .map_err(map_pw_err)?,
            UnlinkParams::ByNodes {
                output_node,
                input_node,
            } => self
                .backend
                .unlink_nodes(PwNodeId(output_node.0), PwNodeId(input_node.0))
                .map_err(map_pw_err)?,
        }
        let rev = self.bump_revision();
        Ok((
            Value::Null,
            vec![make_event(
                rev,
                EventTopic::Graph,
                source,
                serde_json::json!({ "unlinked": true }),
            )],
        ))
    }

    fn handle_graph_set_node_volume(
        &mut self,
        source: ClientSource,
        p: SetNodeVolumeParams,
    ) -> RpcResult {
        if let Some(gain) = p.gain_db {
            self.check_gain_ceiling(gain)?;
        }
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let pw_node = snap.node(PwNodeId(p.node_id.0)).ok_or_else(|| {
            RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("node {} not found", p.node_id),
            )
        })?;
        let prev_gain = Decibels::new(pw_node.gain_db).unwrap_or(Decibels::ZERO);
        let prev_muted = pw_node.muted;
        let next_mute = p.mute.map(|act| apply_toggle(prev_muted, act));
        let next_gain = p.gain_db.unwrap_or(prev_gain);
        let next_muted_val = next_mute.unwrap_or(prev_muted);

        self.tx_log.clear();
        let mut before = self.snapshot_engine_state();
        self.backend
            .set_node_volume(
                PwNodeId(p.node_id.0),
                p.gain_db.map(Decibels::get),
                next_mute,
            )
            .map_err(map_pw_err)?;
        let updated_virtual_id = if let Some(vnode) = self
            .state
            .virtual_nodes
            .iter_mut()
            .find(|v| v.node_id == Some(p.node_id))
        {
            if let Some(gain) = p.gain_db {
                vnode.gain_db = gain;
            }
            if let Some(muted) = next_mute {
                vnode.muted = muted;
            }
            Some(vnode.id.clone())
        } else {
            self.record_hw_touch(
                p.node_id,
                (prev_gain, prev_muted),
                (next_gain, next_muted_val),
            );
            None
        };
        let mut after = self.capture_post_mutation_state();
        before.hardware_volumes = std::mem::take(&mut self.tx_log.before_hw);
        after.hardware_volumes = std::mem::take(&mut self.tx_log.after_hw);

        let rev = self.bump_revision();
        let recorded_during_lease = self.lease_base_state.is_some();
        let entry = self.history.record(
            rev,
            source,
            format!("Set volume on node {}", p.node_id),
            before,
            after,
            Some(format!("graph.volume:{}", p.node_id.0)),
            None,
            recorded_during_lease,
        );
        self.mark_profile_dirty();
        let mut events = vec![make_event(
            rev,
            EventTopic::Graph,
            source,
            serde_json::json!({ "node_id": p.node_id }),
        )];
        if let Some(vid) = updated_virtual_id {
            events.push(make_event(
                rev,
                EventTopic::Mixer,
                source,
                serde_json::json!({ "target": vid, "node_id": p.node_id }),
            ));
        }
        events.push(make_event(
            rev,
            EventTopic::History,
            source,
            serde_json::to_value(&entry).unwrap_or(Value::Null),
        ));
        Ok((Value::Null, events))
    }

    fn dispatch_virtual(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::VIRTUAL_LIST => to_ok(&self.state.virtual_nodes, Vec::new()),
            method::VIRTUAL_CREATE => {
                let p: CreateVirtualParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Create virtual node {:?}", p.id),
                    None,
                    EventTopic::Virtual,
                    |engine| engine.op_create_virtual(p),
                )
            }
            method::VIRTUAL_UPDATE => {
                let p: UpdateVirtualParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Update virtual node {:?}", p.id),
                    None,
                    EventTopic::Virtual,
                    |engine| engine.op_update_virtual(p),
                )
            }
            method::VIRTUAL_DELETE => {
                let p: DeleteVirtualParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Delete virtual node {:?}", p.id),
                    None,
                    EventTopic::Virtual,
                    |engine| engine.op_delete_virtual(&p.id),
                )
            }
            _ => unknown_method(method_name),
        }
    }

    fn dispatch_route(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::ROUTE_LIST_APPS => {
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let apps = self.collect_apps(&snap);
                to_ok(&apps, Vec::new())
            }
            method::ROUTE_ASSIGN_APP => {
                let p: AssignAppParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Route app {} to {}", p.app_node_id, p.target),
                    None,
                    EventTopic::Route,
                    |engine| engine.op_assign_app(&p),
                )
            }
            method::ROUTE_RULES_LIST => to_ok(&self.state.rules, Vec::new()),
            method::ROUTE_RULES_ADD => {
                let p: AddRuleParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Add routing rule {:?} -> {}", p.pattern, p.target),
                    None,
                    EventTopic::Route,
                    |engine| engine.op_add_rule(p),
                )
            }
            method::ROUTE_RULES_REMOVE => {
                let p: RemoveRuleParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Remove routing rule {:?}", p.id),
                    None,
                    EventTopic::Route,
                    |engine| engine.op_remove_rule(&p.id),
                )
            }
            method::ROUTE_PATCHBAY_LIST => to_ok(&self.state.patchbay_rules, Vec::new()),
            method::ROUTE_PATCHBAY_ADD => {
                let p: klang_protocol::AddPatchbayRuleParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Add patchbay rule {} -> {}", p.output_node, p.input_node),
                    None,
                    EventTopic::Route,
                    |engine| engine.op_add_patchbay_rule(p),
                )
            }
            method::ROUTE_PATCHBAY_REMOVE => {
                let p: RemoveRuleParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Remove patchbay rule {:?}", p.id),
                    None,
                    EventTopic::Route,
                    |engine| engine.op_remove_patchbay_rule(&p.id),
                )
            }
            _ => unknown_method(method_name),
        }
    }

    fn dispatch_mixer(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::MIXER_SET_GAIN => {
                let p: SetGainParams = parse_params(params)?;
                let key = format!("mixer.gain:{}", p.target);
                self.mutate(
                    source,
                    format!("Set gain on {} to {}", p.target, p.gain_db),
                    Some(key),
                    EventTopic::Mixer,
                    |engine| engine.op_set_gain(&p),
                )
            }
            method::MIXER_SET_PAN => {
                let p: SetPanParams = parse_params(params)?;
                let key = format!("mixer.pan:{}", p.target);
                self.mutate(
                    source,
                    format!("Set pan on {}", p.target),
                    Some(key),
                    EventTopic::Mixer,
                    |engine| engine.op_set_pan(&p),
                )
            }
            method::MIXER_SET_MUTE => {
                let p: ToggleTargetParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Update mute on {}", p.target),
                    None,
                    EventTopic::Mixer,
                    |engine| engine.op_set_mute(&p),
                )
            }
            method::MIXER_SET_SOLO => {
                let p: ToggleTargetParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Update solo on {}", p.target),
                    None,
                    EventTopic::Mixer,
                    |engine| engine.op_set_solo(&p),
                )
            }
            method::MIXER_SET_MONO => {
                let p: ToggleTargetParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Update mono on {}", p.target),
                    None,
                    EventTopic::Mixer,
                    |engine| engine.op_set_mono(&p),
                )
            }
            method::MIXER_SET_SEND => {
                let p: SetSendParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Update send {} -> {}", p.source, p.destination),
                    None,
                    EventTopic::Mixer,
                    |engine| engine.op_set_send(&p),
                )
            }
            _ => unknown_method(method_name),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "flat dispatch table for all dsp.* RPC methods"
    )]
    fn dispatch_dsp(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::DSP_GET_CHAIN => {
                let p: TargetNodeParams = parse_params(params)?;
                to_ok(&self.dsp_chain(&p.target)?, Vec::new())
            }
            method::DSP_ADD_EFFECT => {
                let p: AddEffectParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Add DSP effect on {}", p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_add_effect(p),
                )
            }
            method::DSP_UPDATE_EFFECT => {
                let p: UpdateEffectParams = parse_params(params)?;
                let key = format!("dsp.update:{}:{}", p.target, p.slot_id);
                self.mutate(
                    source,
                    format!("Update DSP slot {} on {}", p.slot_id, p.target),
                    Some(key),
                    EventTopic::Dsp,
                    |engine| engine.op_update_effect(p),
                )
            }
            method::DSP_SET_BYPASS => {
                let p: SetBypassParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Toggle DSP bypass on {}", p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_set_bypass(&p),
                )
            }
            method::DSP_REORDER => {
                let p: ReorderEffectsParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Reorder DSP chain on {}", p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_reorder_effects(&p),
                )
            }
            method::DSP_REMOVE_EFFECT => {
                let p: RemoveEffectParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Remove DSP slot {} on {}", p.slot_id, p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_remove_effect(&p),
                )
            }
            method::DSP_IMPORT_AUTOEQ => {
                let p: ImportAutoEqParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Import AutoEQ profile on {}", p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_import_autoeq(&p),
                )
            }
            method::DSP_EXPORT_AUTOEQ => {
                let p: TargetNodeParams = parse_params(params)?;
                let chain = self.dsp_chain(&p.target)?;
                let eq = chain.iter().find_map(|slot| match &slot.effect {
                    DspEffectParams::ParametricEq { preamp_db, bands } => Some((*preamp_db, bands)),
                    DspEffectParams::NoiseSuppression { .. }
                    | DspEffectParams::NoiseGate { .. }
                    | DspEffectParams::Compressor { .. }
                    | DspEffectParams::Limiter { .. }
                    | DspEffectParams::DeEsser { .. }
                    | DspEffectParams::Crossfeed { .. }
                    | DspEffectParams::StereoTools { .. }
                    | DspEffectParams::SignalGenerator { .. }
                    | DspEffectParams::Loudness { .. }
                    | DspEffectParams::MultibandCompressor { .. }
                    | DspEffectParams::Convolver { .. }
                    | DspEffectParams::SidechainDucker { .. }
                    | DspEffectParams::Crossover { .. }
                    | DspEffectParams::External { .. } => None,
                });
                let Some((preamp_db, bands)) = eq else {
                    return Err(RpcError::new(
                        RpcErrorCode::NOT_FOUND,
                        format!("no parametric_eq slot found on {:?}", p.target),
                    ));
                };
                let formatted = format_autoeq(preamp_db, bands)?;
                to_ok(&formatted, Vec::new())
            }
            method::DSP_PLUGINS_LIST
            | method::DSP_PLUGINS_PARAMS
            | method::DSP_PRESETS_LIST
            | method::DSP_PRESETS_LOAD
            | method::DSP_PRESETS_SAVE
            | method::DSP_CHAINS_LIST
            | method::DSP_CHAINS_SAVE
            | method::DSP_CHAINS_LOAD
            | method::DSP_CHAINS_DELETE
            | method::DSP_AB_STORE
            | method::DSP_AB_SWAP
            | method::DSP_AB_CLEAR => self.dispatch_dsp_presets(source, method_name, params),
            _ => unknown_method(method_name),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "flat dispatch table for dsp preset, chain, plugin, and A/B RPCs"
    )]
    fn dispatch_dsp_presets(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::DSP_PLUGINS_LIST => to_ok(
                &list_external_dsp_plugins(self.plugin_host.as_ref()),
                Vec::new(),
            ),
            method::DSP_PLUGINS_PARAMS => {
                let req: klang_protocol::DspPluginParamsRequest = parse_params(params)?;
                let list = inspect_external_dsp_plugin_params(self.plugin_host.as_ref(), &req)?;
                to_ok(&list, Vec::new())
            }
            method::DSP_PRESETS_LIST => {
                let p: ListPresetsParams = parse_optional_params(params)?;
                let presets = if let Some(effect) = p.effect {
                    self.store.list_presets(&effect).map_err(map_cfg_err)?
                } else {
                    let mut all = Vec::new();
                    for effect in self.store.list_preset_effects().map_err(map_cfg_err)? {
                        for name in self.store.list_presets(&effect).map_err(map_cfg_err)? {
                            all.push(format!("{effect}/{name}"));
                        }
                    }
                    all
                };
                to_ok(&presets, Vec::new())
            }
            method::DSP_PRESETS_LOAD => {
                let p: LoadPresetParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Load DSP preset {}/{} on {}", p.effect, p.name, p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_load_preset(&p),
                )
            }
            method::DSP_PRESETS_SAVE => {
                let p: SavePresetParams = parse_params(params)?;
                validate_dsp_effect(&p.params)?;
                self.check_dsp_effect_gain_ceiling(&p.params)?;
                let (kind, table) = dsp_effect_to_table(&p.params)?;
                if kind != p.effect {
                    return Err(RpcError::new(
                        RpcErrorCode::INVALID_PARAMS,
                        format!(
                            "preset effect {:?} does not match params type {:?}",
                            p.effect, kind
                        ),
                    ));
                }
                let preset = EffectPresetConfig {
                    effect: p.effect.clone(),
                    description: None,
                    params: table,
                };
                self.store
                    .save_preset(&p.effect, &p.name, &preset)
                    .map_err(map_cfg_err)?;
                let rev = self.bump_revision();
                Ok((
                    Value::Null,
                    vec![make_event(
                        rev,
                        EventTopic::Dsp,
                        source,
                        serde_json::json!({ "saved_preset": format!("{}/{}", p.effect, p.name) }),
                    )],
                ))
            }
            method::DSP_CHAINS_LIST => self.handle_dsp_chains_list(),
            method::DSP_CHAINS_SAVE => {
                let p: SaveChainPresetParams = parse_params(params)?;
                self.handle_dsp_chains_save(&p)
            }
            method::DSP_CHAINS_LOAD => {
                let p: LoadChainPresetParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("Load DSP chain preset {} on {}", p.name, p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_load_chain_preset(&p),
                )
            }
            method::DSP_CHAINS_DELETE => {
                let p: ChainPresetNameParams = parse_params(params)?;
                self.store
                    .delete_chain_preset(&p.name)
                    .map_err(map_cfg_err)?;
                to_ok(&Value::Null, Vec::new())
            }
            method::DSP_AB_STORE => {
                let p: TargetNodeParams = parse_params(params)?;
                let chain = self.dsp_chain(&p.target)?;
                self.state.ab_chains.insert(p.target, chain);
                to_ok(&Value::Null, Vec::new())
            }
            method::DSP_AB_SWAP => {
                let p: TargetNodeParams = parse_params(params)?;
                self.mutate(
                    source,
                    format!("A/B swap DSP chain on {}", p.target),
                    None,
                    EventTopic::Dsp,
                    |engine| engine.op_ab_swap(&p.target),
                )
            }
            method::DSP_AB_CLEAR => {
                let p: TargetNodeParams = parse_params(params)?;
                self.state.ab_chains.remove(&p.target);
                to_ok(&Value::Null, Vec::new())
            }
            _ => unknown_method(method_name),
        }
    }

    fn handle_dsp_chains_list(&self) -> RpcResult {
        let names = self.store.list_chain_presets().map_err(map_cfg_err)?;
        let mut summaries = Vec::with_capacity(names.len());
        for name in names {
            if let Ok(preset) = self.store.load_chain_preset(&name) {
                summaries.push(ChainPresetSummary {
                    name,
                    description: preset.description,
                    slot_count: preset.slots.len(),
                });
            }
        }
        to_ok(&summaries, Vec::new())
    }

    fn handle_dsp_chains_save(&self, p: &SaveChainPresetParams) -> RpcResult {
        validate_slug("chain", &p.name).map_err(map_cfg_err)?;
        let chain = self.dsp_chain(&p.target)?;
        let mut slots = Vec::with_capacity(chain.len());
        for slot in &chain {
            slots.push(dsp_slot_to_config(slot)?);
        }
        let preset = ChainPresetConfig {
            description: p.description.clone(),
            slots,
        };
        self.store
            .save_chain_preset(&p.name, &preset)
            .map_err(map_cfg_err)?;
        to_ok(
            &ChainPresetSummary {
                name: p.name.clone(),
                description: preset.description,
                slot_count: preset.slots.len(),
            },
            Vec::new(),
        )
    }

    pub(super) fn op_ab_swap(&mut self, target: &str) -> Result<Value, RpcError> {
        let Some(stored) = self.state.ab_chains.get(target).cloned() else {
            return Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("no A/B snapshot stored for target {target:?}"),
            ));
        };
        for slot in &stored {
            self.check_dsp_effect_gain_ceiling(&slot.effect)?;
        }
        let active_chain = self.dsp_chain_mut(target)?;
        let previous = std::mem::replace(active_chain, stored);
        self.state.ab_chains.insert(target.to_string(), previous);
        let active = self.dsp_chain(target)?;
        serde_json::to_value(&active).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("failed to serialize A/B swapped chain: {err}"),
            )
        })
    }

    pub(super) fn op_load_chain_preset(
        &mut self,
        p: &LoadChainPresetParams,
    ) -> Result<Value, RpcError> {
        let preset = self.store.load_chain_preset(&p.name).map_err(map_cfg_err)?;
        let mut converted = Vec::with_capacity(preset.slots.len());
        for slot_cfg in &preset.slots {
            let slot = dsp_slot_from_config(slot_cfg)?;
            validate_dsp_effect(&slot.effect)?;
            if let DspEffectParams::ParametricEq { preamp_db, .. } = &slot.effect {
                self.check_gain_ceiling(*preamp_db)?;
            }
            converted.push(slot);
        }
        let target_chain = self.dsp_chain_mut(&p.target)?;
        target_chain.clone_from(&converted);
        serde_json::to_value(&converted).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("failed to serialize loaded chain preset: {err}"),
            )
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "dispatches all profile.* and profile.leases.* RPC methods"
    )]
    fn dispatch_profile(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::PROFILE_LIST => {
                let names = self.store.list_profiles().map_err(map_cfg_err)?;
                let summaries: Vec<ProfileSummary> = names
                    .into_iter()
                    .map(|name| ProfileSummary {
                        active: self.state.active_profile.as_deref() == Some(name.as_str()),
                        name,
                    })
                    .collect();
                to_ok(&summaries, Vec::new())
            }
            method::PROFILE_CREATE => {
                let p: CreateProfileParams = parse_params(params)?;
                self.handle_profile_create(source, p)
            }
            method::PROFILE_SAVE => {
                let p: ProfileNameParams = parse_params(params)?;
                let cfg = self.export_profile_config()?;
                self.store
                    .save_profile(&p.name, &cfg)
                    .map_err(map_cfg_err)?;
                self.state.active_profile = Some(p.name.clone());
                self.dirty_profile = false;
                self.remember_active_profile(&p.name);
                let rev = self.bump_revision();
                Ok((
                    Value::Null,
                    vec![make_event(
                        rev,
                        EventTopic::Profile,
                        source,
                        serde_json::json!({ "saved": p.name }),
                    )],
                ))
            }
            method::PROFILE_LOAD => {
                let p: ProfileNameParams = parse_params(params)?;
                let pre_lease_base = self.lease_base_state.take();
                let res = match self.handle_profile_load(source, &p, pre_lease_base.clone()) {
                    Ok(res) => res,
                    Err(err) => {
                        self.lease_base_state = pre_lease_base;
                        return Err(err);
                    }
                };
                self.profile_leases.clear();
                Ok(res)
            }
            method::PROFILE_LEASES_ACQUIRE => {
                let p: AcquireProfileLeaseParams = parse_params(params)?;
                self.handle_profile_lease_acquire(source, &p)
            }
            method::PROFILE_LEASES_HEARTBEAT => {
                let p: ProfileLeaseTokenParams = parse_params(params)?;
                self.handle_profile_lease_heartbeat(source, &p)
            }
            method::PROFILE_LEASES_RELEASE => {
                let p: ProfileLeaseTokenParams = parse_params(params)?;
                self.handle_profile_lease_release(source, &p)
            }
            method::PROFILE_LEASES_LIST => {
                let events = self
                    .reconcile_profile_leases(ClientSource::Internal)
                    .unwrap_or_default();
                let list = self.list_profile_lease_infos();
                to_ok(&list, events)
            }
            method::PROFILE_DELETE => {
                let p: ProfileNameParams = parse_params(params)?;
                let deleted_config = self.store.load_profile(&p.name).map_err(map_cfg_err)?;
                let before = self.snapshot_engine_state();
                self.store.delete_profile(&p.name).map_err(map_cfg_err)?;
                if self.state.active_profile.as_deref() == Some(p.name.as_str()) {
                    self.state.active_profile = None;
                }
                let prev_winner = self.winning_lease_token().map(str::to_owned);
                let had_leases = !self.profile_leases.is_empty();
                self.profile_leases.retain(|l| l.profile != p.name);
                let lease_changed = self.winning_lease_token() != prev_winner.as_deref()
                    || (had_leases && self.profile_leases.is_empty());
                if let Some(base) = &mut self.lease_base_state
                    && base.active_profile.as_deref() == Some(p.name.as_str())
                {
                    base.active_profile = None;
                }
                let after = self.capture_post_mutation_state();
                let rev = self.bump_revision();
                let entry = self.history.record(
                    rev,
                    source,
                    format!("Delete profile {:?}", p.name),
                    before,
                    after,
                    None,
                    Some(ProfileDiskOp::Deleted {
                        name: p.name.clone(),
                        config: Box::new(deleted_config),
                    }),
                    false,
                );
                let mut events = vec![
                    make_event(
                        rev,
                        EventTopic::Profile,
                        source,
                        serde_json::json!({ "deleted": p.name }),
                    ),
                    make_event(
                        rev,
                        EventTopic::History,
                        source,
                        serde_json::to_value(&entry).unwrap_or(Value::Null),
                    ),
                ];
                if lease_changed {
                    match self.reconcile_profile_leases(source) {
                        Ok(lease_events) => events.extend(lease_events),
                        Err(err) => {
                            tracing::warn!(
                                profile = %p.name,
                                error = %err.message,
                                "failed to reconcile profile leases after profile delete"
                            );
                        }
                    }
                }
                Ok((Value::Null, events))
            }
            _ => unknown_method(method_name),
        }
    }

    fn handle_profile_load(
        &mut self,
        source: ClientSource,
        p: &ProfileNameParams,
        pre_lease_base: Option<EngineState>,
    ) -> RpcResult {
        if self.global.auto_save
            && self.dirty_profile
            && self.state.active_profile.as_deref() != Some(p.name.as_str())
        {
            self.flush_autosave();
        }
        let profile = self.store.load_profile(&p.name).map_err(map_cfg_err)?;
        let outcome = self.mutate_with_history_before(
            source,
            format!("Load profile {:?}", p.name),
            EventTopic::Profile,
            pre_lease_base,
            |engine| {
                engine.apply_profile_config(
                    Some(p.name.clone()),
                    &profile,
                    GainCeilingPolicy::Reject,
                )?;
                Ok(Value::Null)
            },
        )?;
        self.dirty_profile = false;
        self.remember_active_profile(&p.name);
        Ok(outcome)
    }

    fn validate_lease_ttl(ttl_secs: Option<u64>) -> Result<u64, RpcError> {
        let ttl = ttl_secs.unwrap_or(DEFAULT_PROFILE_LEASE_TTL_SECS);
        if !(MIN_PROFILE_LEASE_TTL_SECS..=MAX_PROFILE_LEASE_TTL_SECS).contains(&ttl) {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!(
                    "ttl_secs must be in {MIN_PROFILE_LEASE_TTL_SECS}..={MAX_PROFILE_LEASE_TTL_SECS}, got {ttl}"
                ),
            ));
        }
        Ok(ttl)
    }

    fn winning_lease_token(&self) -> Option<&str> {
        self.profile_leases
            .iter()
            .max_by_key(|l| (l.priority, l.seq))
            .map(|l| l.token.as_str())
    }

    pub(super) fn list_profile_lease_infos(&self) -> Vec<ProfileLeaseInfo> {
        let winner = self.winning_lease_token();
        self.profile_leases
            .iter()
            .map(|l| ProfileLeaseInfo {
                token: l.token.clone(),
                profile: l.profile.clone(),
                owner: l.owner.clone(),
                priority: l.priority,
                ttl_secs: l.ttl_secs,
                active: winner == Some(l.token.as_str()),
            })
            .collect()
    }

    pub(super) fn reconcile_profile_leases(
        &mut self,
        source: ClientSource,
    ) -> Result<Vec<EventNotification>, RpcError> {
        let now = std::time::Instant::now();
        self.profile_leases.retain(|l| l.expires_at > now);

        if let Some(winner) = self
            .profile_leases
            .iter()
            .max_by_key(|l| (l.priority, l.seq))
        {
            let target_profile = winner.profile.clone();
            if self.state.active_profile.as_deref() == Some(target_profile.as_str()) {
                return Ok(Vec::new());
            }
            self.flush_autosave();
            let cfg = self
                .store
                .load_profile(&target_profile)
                .map_err(map_cfg_err)?;
            let (_val, events) = self.mutate_automatic(source, EventTopic::Profile, |engine| {
                engine.apply_profile_config(
                    Some(target_profile.clone()),
                    &cfg,
                    GainCeilingPolicy::Reject,
                )?;
                Ok(serde_json::json!({ "leased_profile": target_profile }))
            })?;
            self.dirty_profile = false;
            return Ok(events);
        }

        // No active leases remain: restore the exact pre-lease live state (including any unsaved
        // edits and whether or not a named profile was active).
        if let Some(base_state) = self.lease_base_state.clone() {
            let restored_profile = base_state.active_profile.clone();
            let (_val, events) = self.mutate_automatic(source, EventTopic::Profile, |engine| {
                let current = engine.snapshot_engine_state();
                engine.reconcile_transition(
                    &current,
                    &base_state,
                    super::ReconcileErrorMode::BestEffort,
                )?;
                engine
                    .state
                    .active_profile
                    .clone_from(&base_state.active_profile);
                Ok(serde_json::json!({ "leased_profile": restored_profile }))
            })?;
            self.dirty_profile = false;
            self.lease_base_state = None;
            self.history.prune_during_lease();
            return Ok(events);
        }

        Ok(Vec::new())
    }

    fn handle_profile_lease_acquire(
        &mut self,
        source: ClientSource,
        p: &AcquireProfileLeaseParams,
    ) -> RpcResult {
        if p.owner.trim().is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "profile lease owner must not be empty",
            ));
        }
        let ttl_secs = Self::validate_lease_ttl(p.ttl_secs)?;
        // Validate that the requested profile exists before acquiring the lease.
        drop(self.store.load_profile(&p.profile).map_err(map_cfg_err)?);

        let had_leases = !self.profile_leases.is_empty();
        let prev_base_state = self.lease_base_state.clone();
        if !had_leases {
            self.lease_base_state = Some(self.snapshot_live_state());
        }
        let seq = self.next_lease_seq;
        self.next_lease_seq += 1;
        let token = format!("lease-{seq}");
        let expires_at = std::time::Instant::now() + std::time::Duration::from_secs(ttl_secs);
        self.profile_leases.push(ProfileLease {
            token: token.clone(),
            profile: p.profile.clone(),
            owner: p.owner.clone(),
            priority: p.priority,
            ttl_secs,
            expires_at,
            seq,
        });
        let events = match self.reconcile_profile_leases(source) {
            Ok(evts) => evts,
            Err(err) => {
                self.profile_leases.retain(|l| l.token != token);
                if !had_leases {
                    self.lease_base_state = prev_base_state;
                }
                return Err(err);
            }
        };
        let info = self
            .list_profile_lease_infos()
            .into_iter()
            .find(|l| l.token == token)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::INTERNAL_ERROR,
                    "newly acquired profile lease missing",
                )
            })?;
        to_ok(&info, events)
    }

    fn handle_profile_lease_heartbeat(
        &mut self,
        source: ClientSource,
        p: &ProfileLeaseTokenParams,
    ) -> RpcResult {
        let now = std::time::Instant::now();
        self.profile_leases.retain(|l| l.expires_at > now);
        let Some(lease) = self.profile_leases.iter_mut().find(|l| l.token == p.token) else {
            return Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("profile lease {:?} not found or expired", p.token),
            ));
        };
        let ttl_secs = match p.ttl_secs {
            Some(custom) => Self::validate_lease_ttl(Some(custom))?,
            None => lease.ttl_secs,
        };
        lease.ttl_secs = ttl_secs;
        lease.expires_at = now + std::time::Duration::from_secs(ttl_secs);
        let events = self.reconcile_profile_leases(source)?;
        let info = self
            .list_profile_lease_infos()
            .into_iter()
            .find(|l| l.token == p.token)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("profile lease {:?} not found", p.token),
                )
            })?;
        to_ok(&info, events)
    }

    fn handle_profile_lease_release(
        &mut self,
        source: ClientSource,
        p: &ProfileLeaseTokenParams,
    ) -> RpcResult {
        let before = self.profile_leases.len();
        self.profile_leases.retain(|l| l.token != p.token);
        if self.profile_leases.len() == before {
            return Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("profile lease {:?} not found", p.token),
            ));
        }
        let events = self.reconcile_profile_leases(source)?;
        to_ok(&Value::Null, events)
    }

    fn handle_profile_create(&mut self, source: ClientSource, p: CreateProfileParams) -> RpcResult {
        validate_slug("profile", &p.name).map_err(map_cfg_err)?;
        let existing = self.store.list_profiles().map_err(map_cfg_err)?;
        if existing.iter().any(|name| name == &p.name) {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("profile {:?} already exists", p.name),
            ));
        }

        if p.load && self.global.auto_save && self.dirty_profile {
            self.flush_autosave();
        }

        let cfg = if p.copy_current {
            self.export_profile_config()?
        } else {
            ProfileConfig::default()
        };
        self.store
            .save_profile(&p.name, &cfg)
            .map_err(map_cfg_err)?;

        let events = if p.load {
            if p.copy_current {
                self.state.active_profile = Some(p.name.clone());
                self.dirty_profile = false;
                self.remember_active_profile(&p.name);
                let rev = self.bump_revision();
                vec![make_event(
                    rev,
                    EventTopic::Profile,
                    source,
                    serde_json::json!({ "created": p.name, "active": true }),
                )]
            } else {
                let (_, evts) = self.mutate(
                    source,
                    format!("Create and load profile {:?}", p.name),
                    None,
                    EventTopic::Profile,
                    |engine| {
                        engine.apply_profile_config(
                            Some(p.name.clone()),
                            &cfg,
                            GainCeilingPolicy::Reject,
                        )?;
                        Ok(Value::Null)
                    },
                )?;
                self.dirty_profile = false;
                self.remember_active_profile(&p.name);
                evts
            }
        } else {
            let rev = self.bump_revision();
            vec![make_event(
                rev,
                EventTopic::Profile,
                source,
                serde_json::json!({ "created": p.name, "active": false }),
            )]
        };

        let summary = ProfileSummary {
            active: self.state.active_profile.as_deref() == Some(p.name.as_str()),
            name: p.name,
        };
        to_ok(&summary, events)
    }

    fn dispatch_history(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::HISTORY_BATCH => {
                let p: BatchParams = parse_params(params)?;
                self.execute_batch(source, p)
            }
            method::HISTORY_UNDO => {
                let p: UndoRedoParams = if params.is_null() {
                    UndoRedoParams { count: 1 }
                } else {
                    parse_params(params)?
                };
                self.execute_undo(source, p.count)
            }
            method::HISTORY_REDO => {
                let p: UndoRedoParams = if params.is_null() {
                    UndoRedoParams { count: 1 }
                } else {
                    parse_params(params)?
                };
                self.execute_redo(source, p.count)
            }
            method::HISTORY_LIST => to_ok(&self.history.entries(), Vec::new()),
            _ => unknown_method(method_name),
        }
    }
}

fn check_protocol_compatible(version: &str) -> Result<(), RpcError> {
    if !protocol_is_compatible(version) {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!(
                "incompatible or malformed protocol version {version:?}; daemon supports {PROTOCOL_VERSION}"
            ),
        ));
    }
    Ok(())
}

/// Lists all external CLAP/LV2 plugins discovered by `plugin_host`, mapped to wire protocol types.
pub fn list_external_dsp_plugins(
    plugin_host: &dyn klang_dsp::ExternalPluginHost,
) -> Vec<klang_protocol::DspPluginInfo> {
    plugin_host
        .discover()
        .into_iter()
        .map(|d| klang_protocol::DspPluginInfo {
            id: d.id,
            name: d.name,
            format: match d.format {
                klang_dsp::ExternalPluginFormat::Clap => klang_protocol::DspPluginFormat::Clap,
                klang_dsp::ExternalPluginFormat::Lv2 => klang_protocol::DspPluginFormat::Lv2,
            },
            bundle_path: d.bundle_path.display().to_string(),
            vendor: d.vendor,
            version: d.version,
        })
        .collect()
}

/// Inspects parameters exposed by an external CLAP/LV2 plugin, mapping host errors to JSON-RPC
/// error codes.
///
/// # Errors
/// Returns [`RpcError`] with `NOT_FOUND`, `INVALID_PARAMS`, or `INTERNAL_ERROR` if inspection
/// fails.
pub fn inspect_external_dsp_plugin_params(
    plugin_host: &dyn klang_dsp::ExternalPluginHost,
    req: &klang_protocol::DspPluginParamsRequest,
) -> Result<Vec<klang_protocol::DspPluginParamInfo>, RpcError> {
    let fmt = match req.format {
        klang_protocol::DspPluginFormat::Clap => klang_dsp::ExternalPluginFormat::Clap,
        klang_protocol::DspPluginFormat::Lv2 => klang_dsp::ExternalPluginFormat::Lv2,
    };
    let discovered = plugin_host
        .inspect_params(fmt, &req.plugin_id)
        .map_err(|err| {
            let code = match err {
                klang_dsp::ExternalPluginError::NotFound(_) => RpcErrorCode::NOT_FOUND,
                klang_dsp::ExternalPluginError::InvalidId(_) => RpcErrorCode::INVALID_PARAMS,
                klang_dsp::ExternalPluginError::LoadFailed(_)
                | klang_dsp::ExternalPluginError::HostUnavailable(_) => {
                    RpcErrorCode::INTERNAL_ERROR
                }
            };
            RpcError::new(code, err.to_string())
        })?;
    Ok(discovered
        .into_iter()
        .map(|d| klang_protocol::DspPluginParamInfo {
            id: d.id,
            name: d.name,
            min: d.min,
            max: d.max,
            default: d.default,
            current: d.current,
            is_toggle: d.is_toggle,
            is_stepped: d.is_stepped,
            unit: d.unit,
        })
        .collect())
}

fn unknown_method(method_name: &str) -> RpcResult {
    Err(RpcError::new(
        RpcErrorCode::METHOD_NOT_FOUND,
        format!("unknown method {method_name:?}"),
    ))
}
