//! Headless `KlangEngine` composing PipeWire, config persistence, RPC dispatch, and undo/redo.

use std::collections::BTreeMap;

use klang_config::{
    ConfigError, ConfigStore, GlobalConfig, ProfileConfig, RoutingRuleConfig, RuleMatchFieldConfig,
    VirtualNodeConfig, VirtualNodeKindConfig,
};
use klang_protocol::{
    AddEffectParams, AddRuleParams, AppStreamInfo, AssignAppParams, AudioStatus, BatchParams,
    ClientSource, CreateVirtualParams, DaemonSnapshot, Decibels, DeleteVirtualParams, DspSlot,
    EventNotification, EventTopic, HelloParams, HelloResult, LinkInfo, LinkParams, ListNodesParams,
    ListPortsParams, NodeId, NodeInfo, NodeKind, PROTOCOL_VERSION, Pan, PortDirection, PortInfo,
    ProfileNameParams, ProfileSummary, RemoveEffectParams, RemoveRuleParams, ReorderEffectsParams,
    Revision, RoutingRule, RpcError, RpcErrorCode, RpcRequest, RpcResponse, RuleMatchField,
    SetBypassParams, SetDefaultParams, SetGainParams, SetNodeVolumeParams, SetPanParams,
    SetSendParams, TargetNodeParams, ToggleAction, ToggleTargetParams, UndoRedoParams,
    UnlinkParams, UpdateEffectParams, UpdateVirtualParams, VirtualNodeInfo, VirtualNodeKind,
    methods::method, protocol_schema,
};
use klang_pw::{
    GraphSnapshot, LinkId as PwLinkId, MediaClass, NodeId as PwNodeId, PipeWireBackend,
    PortDirection as PwPortDirection, PwError, VirtualNodeKind as PwVirtualKind, VirtualNodeSpec,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::state::{EngineState, HistoryStack};

/// Output of handling a single JSON-RPC 2.0 request.
#[derive(Debug)]
pub struct DispatchOutcome {
    /// JSON-RPC response to send back to the requesting client.
    pub response: RpcResponse,
    /// Push event deltas to broadcast to subscribed clients.
    pub events: Vec<EventNotification>,
}

/// Authoritative headless daemon engine for `klangd`.
#[derive(Debug)]
pub struct KlangEngine {
    backend: Box<dyn PipeWireBackend>,
    store: ConfigStore,
    global: GlobalConfig,
    state: EngineState,
    revision: Revision,
    history: HistoryStack,
    next_rule_seq: u64,
    next_slot_seq: u64,
}

impl KlangEngine {
    /// Initializes a [`KlangEngine`] backed by `backend` and `store`.
    ///
    /// Loads `config.toml` (falling back to defaults if absent) and, if the configured
    /// `default_profile` exists on disk, loads and reconciles it into PipeWire.
    pub fn new(backend: Box<dyn PipeWireBackend>, store: ConfigStore) -> Self {
        let global = store.load_global().unwrap_or_default();
        let history = HistoryStack::new(global.undo_limit);
        let mut engine = Self {
            backend,
            store,
            global,
            state: EngineState::default(),
            revision: Revision::default(),
            history,
            next_rule_seq: 1,
            next_slot_seq: 1,
        };

        let default_profile = engine.global.default_profile.clone();
        if let Ok(profile) = engine.store.load_profile(&default_profile) {
            engine.apply_profile_config(Some(default_profile), &profile);
        }
        engine
    }

    /// Returns the current authoritative [`Revision`].
    pub const fn revision(&self) -> Revision {
        self.revision
    }

    /// Destroys all Klang-managed virtual nodes cleanly in PipeWire during daemon shutdown.
    pub fn shutdown(&mut self) {
        for vnode in &mut self.state.virtual_nodes {
            if let Some(node_id) = vnode.node_id.take() {
                drop(self.backend.destroy_virtual_node(PwNodeId(node_id.0)));
            }
        }
    }

    /// Dispatches one JSON-RPC 2.0 request attributed to `source`.
    pub fn handle_request(&mut self, source: ClientSource, req: &RpcRequest) -> DispatchOutcome {
        if let Err(err) = req.validate() {
            return DispatchOutcome {
                response: RpcResponse::err(
                    Some(req.id.clone()),
                    RpcError::new(RpcErrorCode::INVALID_REQUEST, err.to_string()),
                ),
                events: Vec::new(),
            };
        }

        let params = req.params.clone().unwrap_or(Value::Null);
        match self.dispatch_method(source, req.method.as_str(), params) {
            Ok((value, events)) => DispatchOutcome {
                response: RpcResponse {
                    jsonrpc: klang_protocol::JSONRPC_VERSION.to_owned(),
                    id: Some(req.id.clone()),
                    outcome: klang_protocol::RpcOutcome::Result(value),
                },
                events,
            },
            Err(err) => DispatchOutcome {
                response: RpcResponse::err(Some(req.id.clone()), err),
                events: Vec::new(),
            },
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "top-level JSON-RPC method dispatch table"
    )]
    fn dispatch_method(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        match method_name {
            // system.*
            method::SYSTEM_HELLO => {
                let _hello: HelloParams = parse_params(params)?;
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

            // graph.*
            method::GRAPH_LIST_NODES => {
                let filter: ListNodesParams = parse_optional_params(params)?;
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let mut nodes: Vec<NodeInfo> = snap.nodes.iter().map(convert_node).collect();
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
            method::GRAPH_LINK => {
                let p: LinkParams = parse_params(params)?;
                let ids = self
                    .backend
                    .link_nodes(PwNodeId(p.output_node.0), PwNodeId(p.input_node.0))
                    .map_err(map_pw_err)?;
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
            method::GRAPH_UNLINK => {
                let p: UnlinkParams = parse_params(params)?;
                match p {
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
                let p: SetNodeVolumeParams = parse_params(params)?;
                if let Some(gain) = p.gain_db {
                    self.check_gain_ceiling(gain)?;
                }
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let current_muted = snap
                    .node(PwNodeId(p.node_id.0))
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::NOT_FOUND,
                            format!("node {} not found", p.node_id),
                        )
                    })?
                    .muted;
                let next_mute = p.mute.map(|act| apply_toggle(current_muted, act));
                self.backend
                    .set_node_volume(
                        PwNodeId(p.node_id.0),
                        p.gain_db.map(Decibels::get),
                        next_mute,
                    )
                    .map_err(map_pw_err)?;
                let rev = self.bump_revision();
                Ok((
                    Value::Null,
                    vec![make_event(
                        rev,
                        EventTopic::Graph,
                        source,
                        serde_json::json!({ "node_id": p.node_id }),
                    )],
                ))
            }

            // virtual.*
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

            // route.*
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

            // mixer.*
            method::MIXER_SET_GAIN => {
                let p: SetGainParams = parse_params(params)?;
                self.check_gain_ceiling(p.gain_db)?;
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
                if let Some(gain) = p.gain_db {
                    self.check_gain_ceiling(gain)?;
                }
                self.mutate(
                    source,
                    format!("Update send {} -> {}", p.source, p.destination),
                    None,
                    EventTopic::Mixer,
                    |engine| engine.op_set_send(&p),
                )
            }

            // dsp.*
            method::DSP_GET_CHAIN => {
                let p: TargetNodeParams = parse_params(params)?;
                let node = self.find_virtual(&p.target)?;
                to_ok(&node.dsp_chain, Vec::new())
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

            // profile.*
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
            method::PROFILE_SAVE => {
                let p: ProfileNameParams = parse_params(params)?;
                let cfg = self.export_profile_config();
                self.store
                    .save_profile(&p.name, &cfg)
                    .map_err(map_cfg_err)?;
                self.state.active_profile = Some(p.name.clone());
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
                let profile = self.store.load_profile(&p.name).map_err(map_cfg_err)?;
                self.mutate(
                    source,
                    format!("Load profile {:?}", p.name),
                    None,
                    EventTopic::Profile,
                    |engine| {
                        engine.apply_profile_config(Some(p.name.clone()), &profile);
                        Ok(Value::Null)
                    },
                )
            }
            method::PROFILE_DELETE => {
                let p: ProfileNameParams = parse_params(params)?;
                self.store.delete_profile(&p.name).map_err(map_cfg_err)?;
                if self.state.active_profile.as_deref() == Some(p.name.as_str()) {
                    self.state.active_profile = None;
                }
                let rev = self.bump_revision();
                Ok((
                    Value::Null,
                    vec![make_event(
                        rev,
                        EventTopic::Profile,
                        source,
                        serde_json::json!({ "deleted": p.name }),
                    )],
                ))
            }

            // history.*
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

            _ => Err(RpcError::new(
                RpcErrorCode::METHOD_NOT_FOUND,
                format!("unknown method {method_name:?}"),
            )),
        }
    }

    fn mutate<F>(
        &mut self,
        source: ClientSource,
        label: String,
        coalesce_key: Option<String>,
        topic: EventTopic,
        op: F,
    ) -> Result<(Value, Vec<EventNotification>), RpcError>
    where
        F: FnOnce(&mut Self) -> Result<Value, RpcError>,
    {
        let before = self.state.clone();
        let value = op(self)?;
        let after = self.state.clone();
        let rev = self.bump_revision();
        let entry = self
            .history
            .record(rev, source, label, before, after, coalesce_key);
        let events = vec![
            make_event(rev, topic, source, value.clone()),
            make_event(
                rev,
                EventTopic::History,
                source,
                serde_json::to_value(&entry).unwrap_or(Value::Null),
            ),
        ];
        Ok((value, events))
    }

    fn execute_batch(
        &mut self,
        source: ClientSource,
        batch: BatchParams,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        if let Some(expected) = batch.expected_revision
            && expected != self.revision
        {
            return Err(RpcError::new(
                RpcErrorCode::REVISION_CONFLICT,
                format!(
                    "expected revision {}, current revision is {}",
                    expected, self.revision
                ),
            ));
        }

        let before = self.state.clone();
        for op in batch.operations {
            if let Err(err) = self.apply_batch_op(&op.method, op.params) {
                // Roll back state and PipeWire virtual nodes on any failure.
                self.reconcile_to_state(&before);
                return Err(err);
            }
        }

        let after = self.state.clone();
        let rev = self.bump_revision();
        let entry = self
            .history
            .record(rev, source, batch.label, before, after, None);
        let val = serde_json::to_value(&entry)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        let evt = make_event(rev, EventTopic::History, source, val.clone());
        Ok((val, vec![evt]))
    }

    fn apply_batch_op(&mut self, method_name: &str, params: Value) -> Result<Value, RpcError> {
        match method_name {
            method::VIRTUAL_CREATE => self.op_create_virtual(parse_params(params)?),
            method::VIRTUAL_UPDATE => self.op_update_virtual(parse_params(params)?),
            method::VIRTUAL_DELETE => {
                let p: DeleteVirtualParams = parse_params(params)?;
                self.op_delete_virtual(&p.id)
            }
            method::ROUTE_ASSIGN_APP => self.op_assign_app(&parse_params(params)?),
            method::ROUTE_RULES_ADD => self.op_add_rule(parse_params(params)?),
            method::ROUTE_RULES_REMOVE => {
                let p: RemoveRuleParams = parse_params(params)?;
                self.op_remove_rule(&p.id)
            }
            method::MIXER_SET_GAIN => {
                let p: SetGainParams = parse_params(params)?;
                self.check_gain_ceiling(p.gain_db)?;
                self.op_set_gain(&p)
            }
            method::MIXER_SET_PAN => self.op_set_pan(&parse_params(params)?),
            method::MIXER_SET_MUTE => self.op_set_mute(&parse_params(params)?),
            method::MIXER_SET_SOLO => self.op_set_solo(&parse_params(params)?),
            method::MIXER_SET_MONO => self.op_set_mono(&parse_params(params)?),
            method::MIXER_SET_SEND => {
                let p: SetSendParams = parse_params(params)?;
                if let Some(gain) = p.gain_db {
                    self.check_gain_ceiling(gain)?;
                }
                self.op_set_send(&p)
            }
            method::DSP_ADD_EFFECT => self.op_add_effect(parse_params(params)?),
            method::DSP_UPDATE_EFFECT => self.op_update_effect(parse_params(params)?),
            method::DSP_SET_BYPASS => self.op_set_bypass(&parse_params(params)?),
            method::DSP_REORDER => self.op_reorder_effects(&parse_params(params)?),
            method::DSP_REMOVE_EFFECT => self.op_remove_effect(&parse_params(params)?),
            _ => Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("method {method_name:?} is not supported inside history.batch"),
            )),
        }
    }

    fn execute_undo(
        &mut self,
        source: ClientSource,
        count: usize,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        let mut undone = Vec::new();
        for _ in 0..count.max(1) {
            let Some(record) = self.history.pop_undo() else {
                break;
            };
            self.reconcile_to_state(&record.before);
            undone.push(record.entry.clone());
            self.history.push_redo(record);
        }
        if undone.is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::NOTHING_TO_UNDO,
                "undo stack is empty",
            ));
        }
        let rev = self.bump_revision();
        let val = serde_json::to_value(&undone)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        let evt = make_event(rev, EventTopic::History, source, val.clone());
        Ok((val, vec![evt]))
    }

    fn execute_redo(
        &mut self,
        source: ClientSource,
        count: usize,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        let mut redone = Vec::new();
        for _ in 0..count.max(1) {
            let Some(record) = self.history.pop_redo() else {
                break;
            };
            self.reconcile_to_state(&record.after);
            redone.push(record.entry.clone());
            self.history.push_undo(record);
        }
        if redone.is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::NOTHING_TO_UNDO,
                "redo stack is empty",
            ));
        }
        let rev = self.bump_revision();
        let val = serde_json::to_value(&redone)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        let evt = make_event(rev, EventTopic::History, source, val.clone());
        Ok((val, vec![evt]))
    }

    // -----------------------------------------------------------------------
    // Concrete state operations
    // -----------------------------------------------------------------------

    fn op_create_virtual(&mut self, p: CreateVirtualParams) -> Result<Value, RpcError> {
        if self.state.virtual_nodes.iter().any(|n| n.id == p.id) {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("virtual node {:?} already exists", p.id),
            ));
        }
        let pw_name = virtual_pw_name(p.kind, &p.id);
        let node_id = self
            .backend
            .create_virtual_node(&VirtualNodeSpec {
                node_name: pw_name,
                description: p.label.clone(),
                kind: convert_virtual_kind(p.kind),
                channels: p.channels,
            })
            .map_err(map_pw_err)?;

        let dsp_chain = p
            .dsp
            .into_iter()
            .map(|effect| {
                let slot_id = self.alloc_slot_id();
                DspSlot {
                    slot_id,
                    bypassed: false,
                    effect,
                }
            })
            .collect();

        let info = VirtualNodeInfo {
            id: p.id,
            node_id: Some(NodeId(node_id.0)),
            label: p.label,
            kind: p.kind,
            channels: p.channels,
            color: p.color,
            gain_db: Decibels::ZERO,
            pan: Pan::CENTER,
            muted: false,
            solo: false,
            mono: false,
            sends: BTreeMap::new(),
            dsp_chain,
        };
        let val = serde_json::to_value(&info)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        self.state.virtual_nodes.push(info);
        Ok(val)
    }

    fn op_update_virtual(&mut self, p: UpdateVirtualParams) -> Result<Value, RpcError> {
        let pos = self
            .state
            .virtual_nodes
            .iter()
            .position(|n| n.id == p.id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("virtual node {:?} not found", p.id),
                )
            })?;
        if let Some(node) = self.state.virtual_nodes.get_mut(pos) {
            if let Some(label) = p.label {
                node.label = label;
            }
            if let Some(color) = p.color {
                node.color = Some(color);
            }
        }
        if let Some(target_pos) = p.position {
            let item = self.state.virtual_nodes.remove(pos);
            let clamped = target_pos.min(self.state.virtual_nodes.len());
            self.state.virtual_nodes.insert(clamped, item);
        }
        let updated = self.find_virtual(&p.id)?;
        serde_json::to_value(updated)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
    }

    fn op_delete_virtual(&mut self, id: &str) -> Result<Value, RpcError> {
        let pos = self
            .state
            .virtual_nodes
            .iter()
            .position(|n| n.id == id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("virtual node {id:?} not found"),
                )
            })?;
        let removed = self.state.virtual_nodes.remove(pos);
        if let Some(node_id) = removed.node_id {
            drop(self.backend.destroy_virtual_node(PwNodeId(node_id.0)));
        }
        Ok(Value::Null)
    }

    fn op_assign_app(&mut self, p: &AssignAppParams) -> Result<Value, RpcError> {
        let pw_target = self
            .state
            .virtual_nodes
            .iter()
            .find(|n| n.id == p.target)
            .map_or_else(|| p.target.clone(), |v| virtual_pw_name(v.kind, &v.id));

        self.backend
            .set_stream_target_object(PwNodeId(p.app_node_id.0), Some(&pw_target))
            .map_err(map_pw_err)?;

        if p.remember {
            let snap = self.backend.snapshot().map_err(map_pw_err)?;
            if let Some(stream) = snap.node(PwNodeId(p.app_node_id.0)) {
                let (field, pattern) = if let Some(bin) = &stream.binary {
                    (RuleMatchField::Binary, bin.clone())
                } else {
                    (
                        RuleMatchField::AppName,
                        stream
                            .application_name
                            .clone()
                            .unwrap_or_else(|| stream.name.clone()),
                    )
                };
                if !self
                    .state
                    .rules
                    .iter()
                    .any(|r| r.match_field == field && r.pattern.eq_ignore_ascii_case(&pattern))
                {
                    let id = self.alloc_rule_id();
                    self.state.rules.push(RoutingRule {
                        id,
                        match_field: field,
                        pattern,
                        target: p.target.clone(),
                    });
                }
            }
        }
        Ok(Value::Null)
    }

    fn op_add_rule(&mut self, p: AddRuleParams) -> Result<Value, RpcError> {
        let rule = RoutingRule {
            id: self.alloc_rule_id(),
            match_field: p.match_field,
            pattern: p.pattern,
            target: p.target,
        };
        let val = serde_json::to_value(&rule)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        self.state.rules.push(rule);
        Ok(val)
    }

    fn op_remove_rule(&mut self, id: &str) -> Result<Value, RpcError> {
        let pos = self
            .state
            .rules
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| {
                RpcError::new(RpcErrorCode::NOT_FOUND, format!("rule {id:?} not found"))
            })?;
        self.state.rules.remove(pos);
        Ok(Value::Null)
    }

    fn op_set_gain(&mut self, p: &SetGainParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.gain_db = p.gain_db;
        if let Some(node_id) = node.node_id {
            self.backend
                .set_node_volume(PwNodeId(node_id.0), Some(p.gain_db.get()), None)
                .map_err(map_pw_err)?;
        }
        Ok(Value::Null)
    }

    fn op_set_pan(&mut self, p: &SetPanParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.pan = p.pan;
        Ok(Value::Null)
    }

    fn op_set_mute(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        let next = apply_toggle(node.muted, p.action);
        node.muted = next;
        if let Some(node_id) = node.node_id {
            self.backend
                .set_node_volume(PwNodeId(node_id.0), None, Some(next))
                .map_err(map_pw_err)?;
        }
        Ok(Value::Null)
    }

    fn op_set_solo(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.solo = apply_toggle(node.solo, p.action);
        Ok(Value::Null)
    }

    fn op_set_mono(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.mono = apply_toggle(node.mono, p.action);
        Ok(Value::Null)
    }

    fn op_set_send(&mut self, p: &SetSendParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.source)?;
        let currently_on = node.sends.contains_key(&p.destination);
        let enable = apply_toggle(currently_on, p.action);
        if enable {
            let gain = p.gain_db.unwrap_or(Decibels::ZERO);
            node.sends.insert(p.destination.clone(), gain);
        } else {
            node.sends.remove(&p.destination);
        }
        Ok(Value::Null)
    }

    fn op_add_effect(&mut self, p: AddEffectParams) -> Result<Value, RpcError> {
        let slot_id = self.alloc_slot_id();
        let slot = DspSlot {
            slot_id,
            bypassed: false,
            effect: p.effect,
        };
        let node = self.find_virtual_mut(&p.target)?;
        let idx = p
            .index
            .unwrap_or(node.dsp_chain.len())
            .min(node.dsp_chain.len());
        node.dsp_chain.insert(idx, slot.clone());
        serde_json::to_value(&slot)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
    }

    fn op_update_effect(&mut self, p: UpdateEffectParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        let slot = node
            .dsp_chain
            .iter_mut()
            .find(|s| s.slot_id == p.slot_id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("dsp slot {:?} not found", p.slot_id),
                )
            })?;
        slot.effect = p.effect;
        serde_json::to_value(slot)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
    }

    fn op_set_bypass(&mut self, p: &SetBypassParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        if let Some(slot_id) = &p.slot_id {
            let slot = node
                .dsp_chain
                .iter_mut()
                .find(|s| &s.slot_id == slot_id)
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NOT_FOUND,
                        format!("dsp slot {slot_id:?} not found"),
                    )
                })?;
            slot.bypassed = apply_toggle(slot.bypassed, p.action);
        } else {
            let any_active = node.dsp_chain.iter().any(|s| !s.bypassed);
            let next_bypassed = apply_toggle(!any_active, p.action);
            for slot in &mut node.dsp_chain {
                slot.bypassed = next_bypassed;
            }
        }
        Ok(Value::Null)
    }

    fn op_reorder_effects(&mut self, p: &ReorderEffectsParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        if p.slot_ids.len() != node.dsp_chain.len() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "slot_ids must contain every existing slot exactly once",
            ));
        }
        let mut reordered = Vec::with_capacity(node.dsp_chain.len());
        for id in &p.slot_ids {
            let pos = node
                .dsp_chain
                .iter()
                .position(|s| &s.slot_id == id)
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NOT_FOUND,
                        format!("dsp slot {id:?} not found"),
                    )
                })?;
            reordered.push(node.dsp_chain.remove(pos));
        }
        node.dsp_chain = reordered;
        Ok(Value::Null)
    }

    fn op_remove_effect(&mut self, p: &RemoveEffectParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        let pos = node
            .dsp_chain
            .iter()
            .position(|s| s.slot_id == p.slot_id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("dsp slot {:?} not found", p.slot_id),
                )
            })?;
        node.dsp_chain.remove(pos);
        Ok(Value::Null)
    }

    // -----------------------------------------------------------------------
    // Reconciliation & helpers
    // -----------------------------------------------------------------------

    fn reconcile_to_state(&mut self, desired: &EngineState) {
        // Destroy existing Klang virtual nodes not present in desired.
        for current in &self.state.virtual_nodes {
            if !desired.virtual_nodes.iter().any(|d| d.id == current.id)
                && let Some(node_id) = current.node_id
            {
                drop(self.backend.destroy_virtual_node(PwNodeId(node_id.0)));
            }
        }

        let mut next = desired.clone();
        for vnode in &mut next.virtual_nodes {
            let pw_name = virtual_pw_name(vnode.kind, &vnode.id);
            let existing_id = self
                .backend
                .snapshot()
                .ok()
                .and_then(|snap| snap.node_by_name(&pw_name).map(|n| NodeId(n.id.0)));
            let live_id = if let Some(id) = existing_id {
                Some(id)
            } else {
                self.backend
                    .create_virtual_node(&VirtualNodeSpec {
                        node_name: pw_name,
                        description: vnode.label.clone(),
                        kind: convert_virtual_kind(vnode.kind),
                        channels: vnode.channels,
                    })
                    .ok()
                    .map(|id| NodeId(id.0))
            };
            vnode.node_id = live_id;
            if let Some(id) = live_id {
                drop(self.backend.set_node_volume(
                    PwNodeId(id.0),
                    Some(vnode.gain_db.get()),
                    Some(vnode.muted),
                ));
            }
        }
        self.state = next;
    }

    fn apply_profile_config(&mut self, name: Option<String>, profile: &ProfileConfig) {
        let mut desired = EngineState {
            active_profile: name,
            virtual_nodes: Vec::with_capacity(profile.virtual_nodes.len()),
            rules: Vec::with_capacity(profile.rules.len()),
        };

        for v in &profile.virtual_nodes {
            let sends = v
                .sends
                .iter()
                .filter_map(|(k, &db)| Decibels::new(db).ok().map(|d| (k.clone(), d)))
                .collect();
            desired.virtual_nodes.push(VirtualNodeInfo {
                id: v.id.clone(),
                node_id: None,
                label: v.label.clone(),
                kind: match v.kind {
                    VirtualNodeKindConfig::Sink => VirtualNodeKind::Sink,
                    VirtualNodeKindConfig::Source => VirtualNodeKind::Source,
                },
                channels: v.channels,
                color: v.color.clone(),
                gain_db: Decibels::new(v.gain_db).unwrap_or(Decibels::ZERO),
                pan: Pan::new(v.pan).unwrap_or(Pan::CENTER),
                muted: v.muted,
                solo: v.solo,
                mono: v.mono,
                sends,
                dsp_chain: Vec::new(),
            });
        }
        for r in &profile.rules {
            desired.rules.push(RoutingRule {
                id: r.id.clone(),
                match_field: match r.match_field {
                    RuleMatchFieldConfig::Binary => RuleMatchField::Binary,
                    RuleMatchFieldConfig::AppName => RuleMatchField::AppName,
                    RuleMatchFieldConfig::MediaRole => RuleMatchField::MediaRole,
                },
                pattern: r.pattern.clone(),
                target: r.target.clone(),
            });
        }
        self.reconcile_to_state(&desired);
    }

    fn export_profile_config(&self) -> ProfileConfig {
        ProfileConfig {
            virtual_nodes: self
                .state
                .virtual_nodes
                .iter()
                .map(|v| VirtualNodeConfig {
                    id: v.id.clone(),
                    label: v.label.clone(),
                    kind: match v.kind {
                        VirtualNodeKind::Sink => VirtualNodeKindConfig::Sink,
                        VirtualNodeKind::Source => VirtualNodeKindConfig::Source,
                    },
                    channels: v.channels,
                    color: v.color.clone(),
                    gain_db: v.gain_db.get(),
                    pan: v.pan.get(),
                    muted: v.muted,
                    solo: v.solo,
                    mono: v.mono,
                    sends: v.sends.iter().map(|(k, d)| (k.clone(), d.get())).collect(),
                    dsp_chain: Vec::new(),
                })
                .collect(),
            rules: self
                .state
                .rules
                .iter()
                .map(|r| RoutingRuleConfig {
                    id: r.id.clone(),
                    match_field: match r.match_field {
                        RuleMatchField::Binary => RuleMatchFieldConfig::Binary,
                        RuleMatchField::AppName => RuleMatchFieldConfig::AppName,
                        RuleMatchField::MediaRole => RuleMatchFieldConfig::MediaRole,
                    },
                    pattern: r.pattern.clone(),
                    target: r.target.clone(),
                })
                .collect(),
        }
    }

    fn build_status(&self) -> Result<AudioStatus, RpcError> {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        Ok(AudioStatus {
            pipewire_connected: self.backend.is_live(),
            sample_rate: snap.sample_rate,
            quantum: snap.quantum,
            latency_ms: snap.latency_ms(),
            xruns: 0,
            dsp_cpu_percent: 0.0,
            active_profile: self.state.active_profile.clone(),
            revision: self.revision,
        })
    }

    fn build_snapshot(&self) -> Result<DaemonSnapshot, RpcError> {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let profiles = self
            .store
            .list_profiles()
            .unwrap_or_default()
            .into_iter()
            .map(|name| ProfileSummary {
                active: self.state.active_profile.as_deref() == Some(name.as_str()),
                name,
            })
            .collect();
        Ok(DaemonSnapshot {
            revision: self.revision,
            status: self.build_status()?,
            nodes: snap.nodes.iter().map(convert_node).collect(),
            links: snap.links.iter().map(convert_link).collect(),
            virtual_nodes: self.state.virtual_nodes.clone(),
            apps: self.collect_apps(&snap),
            rules: self.state.rules.clone(),
            profiles,
        })
    }

    fn collect_apps(&self, snap: &GraphSnapshot) -> Vec<AppStreamInfo> {
        snap.nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.media_class,
                    MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
                )
            })
            .map(|n| {
                let target_node_id = snap
                    .links
                    .iter()
                    .find(|l| l.output_node == n.id)
                    .map(|l| NodeId(l.input_node.0));
                let target_virtual_id = target_node_id.and_then(|tid| {
                    self.state
                        .virtual_nodes
                        .iter()
                        .find(|v| v.node_id == Some(tid))
                        .map(|v| v.id.clone())
                });
                AppStreamInfo {
                    node_id: NodeId(n.id.0),
                    app_name: n.application_name.clone().unwrap_or_else(|| n.name.clone()),
                    binary: n.binary.clone(),
                    media_role: n.media_role.clone(),
                    target_node_id,
                    target_virtual_id,
                }
            })
            .collect()
    }

    fn check_gain_ceiling(&self, gain: Decibels) -> Result<(), RpcError> {
        let ceiling = self.global.max_gain_db.min(Decibels::HARD_MAX_GAIN.get());
        if gain.get() > ceiling {
            return Err(RpcError::new(
                RpcErrorCode::SAFETY_LIMIT,
                format!("gain {gain} exceeds safety ceiling +{ceiling:.1} dB"),
            ));
        }
        Ok(())
    }

    fn find_virtual(&self, id: &str) -> Result<&VirtualNodeInfo, RpcError> {
        self.state
            .virtual_nodes
            .iter()
            .find(|n| n.id == id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("virtual node {id:?} not found"),
                )
            })
    }

    fn find_virtual_mut(&mut self, id: &str) -> Result<&mut VirtualNodeInfo, RpcError> {
        self.state
            .virtual_nodes
            .iter_mut()
            .find(|n| n.id == id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("virtual node {id:?} not found"),
                )
            })
    }

    fn bump_revision(&mut self) -> Revision {
        self.revision = self.revision.next();
        self.revision
    }

    fn alloc_rule_id(&mut self) -> String {
        let id = format!("rule-{}", self.next_rule_seq);
        self.next_rule_seq += 1;
        id
    }

    fn alloc_slot_id(&mut self) -> String {
        let id = format!("slot-{}", self.next_slot_seq);
        self.next_slot_seq += 1;
        id
    }
}

fn virtual_pw_name(kind: VirtualNodeKind, id: &str) -> String {
    match kind {
        VirtualNodeKind::Sink => format!("klang.sink.{id}"),
        VirtualNodeKind::Source => format!("klang.source.{id}"),
    }
}

const fn convert_virtual_kind(kind: VirtualNodeKind) -> PwVirtualKind {
    match kind {
        VirtualNodeKind::Sink => PwVirtualKind::Sink,
        VirtualNodeKind::Source => PwVirtualKind::Source,
    }
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "applies ToggleAction to a single boolean flag"
)]
const fn apply_toggle(current: bool, action: ToggleAction) -> bool {
    match action {
        ToggleAction::Enable => true,
        ToggleAction::Disable => false,
        ToggleAction::Toggle => !current,
    }
}

fn convert_node(n: &klang_pw::PwNode) -> NodeInfo {
    NodeInfo {
        id: NodeId(n.id.0),
        name: n.name.clone(),
        label: n.description.clone(),
        kind: match n.media_class {
            MediaClass::AudioSink => NodeKind::Sink,
            MediaClass::AudioSource => NodeKind::Source,
            MediaClass::VirtualSink => NodeKind::VirtualSink,
            MediaClass::VirtualSource => NodeKind::VirtualSource,
            MediaClass::StreamOutputAudio => NodeKind::StreamOut,
            MediaClass::StreamInputAudio => NodeKind::StreamIn,
        },
        klang_managed: n.klang_managed,
        gain_db: Decibels::new(n.gain_db).unwrap_or(Decibels::ZERO),
        muted: n.muted,
        channels: 2,
    }
}

const fn convert_link(l: &klang_pw::PwLink) -> LinkInfo {
    LinkInfo {
        id: klang_protocol::LinkId(l.id.0),
        output_node: NodeId(l.output_node.0),
        output_port: klang_protocol::PortId(l.output_port.0),
        input_node: NodeId(l.input_node.0),
        input_port: klang_protocol::PortId(l.input_port.0),
    }
}

fn make_event(
    revision: Revision,
    topic: EventTopic,
    source: ClientSource,
    payload: Value,
) -> EventNotification {
    EventNotification {
        revision,
        topic,
        source,
        payload,
    }
}

fn to_ok<T: serde::Serialize>(
    value: &T,
    events: Vec<EventNotification>,
) -> Result<(Value, Vec<EventNotification>), RpcError> {
    let json = serde_json::to_value(value)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
    Ok((json, events))
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|err| RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()))
}

fn parse_optional_params<T: DeserializeOwned + Default>(params: Value) -> Result<T, RpcError> {
    if params.is_null() {
        Ok(T::default())
    } else {
        parse_params(params)
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as Result::map_err callback"
)]
fn map_pw_err(err: PwError) -> RpcError {
    match err {
        PwError::UnknownNode(_) | PwError::UnknownPort(_) | PwError::UnknownLink(_) => {
            RpcError::new(RpcErrorCode::NOT_FOUND, err.to_string())
        }
        PwError::DuplicateVirtualNode(_)
        | PwError::NotKlangManaged(_)
        | PwError::IncompatiblePorts { .. }
        | PwError::InvalidSpec(_) => RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()),
        PwError::Backend(_) => RpcError::new(RpcErrorCode::PIPEWIRE_UNAVAILABLE, err.to_string()),
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as Result::map_err callback"
)]
fn map_cfg_err(err: ConfigError) -> RpcError {
    match err {
        ConfigError::NotFound { .. } => RpcError::new(RpcErrorCode::NOT_FOUND, err.to_string()),
        ConfigError::InvalidName { .. } | ConfigError::Validation(_) => {
            RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string())
        }
        ConfigError::Io { .. } | ConfigError::Parse { .. } | ConfigError::Serialize(_) => {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string())
        }
    }
}
