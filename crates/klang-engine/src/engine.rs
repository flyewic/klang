//! Headless `KlangEngine` composing PipeWire, config persistence, RPC dispatch, and undo/redo.

use std::collections::{BTreeMap, HashSet};

use klang_config::{
    ConfigError, ConfigStore, DspSlotConfig, GlobalConfig, ProfileConfig, RoutingRuleConfig,
    RuleMatchFieldConfig, VirtualNodeConfig, VirtualNodeKindConfig,
};
use klang_protocol::{
    AddEffectParams, AddRuleParams, AppStreamInfo, AssignAppParams, AudioStatus, BatchParams,
    ClientSource, CreateVirtualParams, DaemonSnapshot, Decibels, DeleteVirtualParams,
    DspEffectParams, DspSlot, EventNotification, EventTopic, HelloParams, HelloResult, LinkInfo,
    LinkParams, ListNodesParams, ListPortsParams, NodeId, NodeInfo, NodeKind, PROTOCOL_VERSION,
    Pan, PortDirection, PortInfo, ProfileNameParams, ProfileSummary, RemoveEffectParams,
    RemoveRuleParams, ReorderEffectsParams, Revision, RoutingRule, RpcError, RpcErrorCode,
    RpcRequest, RpcResponse, RuleMatchField, SetBypassParams, SetDefaultParams, SetGainParams,
    SetNodeVolumeParams, SetPanParams, SetSendParams, TargetNodeParams, ToggleAction,
    ToggleTargetParams, UndoRedoParams, UnlinkParams, UpdateEffectParams, UpdateVirtualParams,
    VirtualNodeInfo, VirtualNodeKind, methods::method, protocol_schema,
};
use klang_pw::{
    GraphSnapshot, LinkId as PwLinkId, MatchRule, MediaClass, NodeId as PwNodeId, PipeWireBackend,
    PortDirection as PwPortDirection, PwError, RuleField, VirtualNodeKind as PwVirtualKind,
    VirtualNodeSpec, match_stream_to_target,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::state::{EngineState, HistoryStack, ProfileDiskOp, UndoRecord};

/// Policy for handling gains above the configured safety ceiling when loading a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GainCeilingPolicy {
    /// Reject the profile with [`RpcErrorCode::SAFETY_LIMIT`] (used by `profile.load`).
    Reject,
    /// Clamp gains down to the configured ceiling (used on daemon startup).
    Clamp,
}

/// Error-handling mode during PipeWire state reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReconcileErrorMode {
    /// Propagate PipeWire node creation errors (used by `profile.load`).
    Strict,
    /// Best-effort reconciliation (used during undo, redo, rollback, and startup).
    BestEffort,
}

/// Resolved target for `mixer.set_gain` and `mixer.set_mute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MixerTarget {
    /// Index into `self.state.virtual_nodes`.
    Virtual(usize),
    /// Non-virtual PipeWire node ID.
    Hardware(NodeId),
}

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
        let mut engine = Self::init_empty(backend, store);
        let default_profile = engine.global.default_profile.clone();
        if let Ok(profile) = engine.store.load_profile(&default_profile) {
            drop(engine.apply_profile_config(
                Some(default_profile),
                &profile,
                GainCeilingPolicy::Clamp,
            ));
        }
        engine
    }

    /// Initializes a [`KlangEngine`] with an optional explicit startup profile override.
    ///
    /// When `startup_profile` is `Some(name)`, `global.default_profile` is skipped and `name`
    /// must exist and reconcile cleanly. When `None`, behaves identically to [`Self::new`].
    ///
    /// # Errors
    /// Returns [`RpcError`] if an explicit `startup_profile` cannot be loaded or reconciled.
    pub fn with_startup_profile(
        backend: Box<dyn PipeWireBackend>,
        store: ConfigStore,
        startup_profile: Option<&str>,
    ) -> Result<Self, RpcError> {
        let Some(name) = startup_profile else {
            return Ok(Self::new(backend, store));
        };
        let mut engine = Self::init_empty(backend, store);
        let profile = engine.store.load_profile(name).map_err(map_cfg_err)?;
        engine.apply_profile_config(Some(name.to_owned()), &profile, GainCeilingPolicy::Clamp)?;
        Ok(engine)
    }

    fn init_empty(backend: Box<dyn PipeWireBackend>, store: ConfigStore) -> Self {
        let global = store.load_global().unwrap_or_default();
        let history = HistoryStack::new(global.undo_limit);
        Self {
            backend,
            store,
            global,
            state: EngineState::default(),
            revision: Revision::default(),
            history,
            next_rule_seq: 1,
            next_slot_seq: 1,
        }
    }

    /// Returns the current authoritative [`Revision`].
    pub const fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns `true` when backed by a live PipeWire daemon.
    pub fn is_live(&self) -> bool {
        self.backend.is_live()
    }

    /// Returns the name of the currently active profile, if any.
    pub fn active_profile(&self) -> Option<&str> {
        self.state.active_profile.as_deref()
    }

    /// Applies stored auto-routing rules to all active PipeWire application streams.
    ///
    /// Returns the number of streams whose `target.object` metadata was updated.
    ///
    /// # Errors
    /// Returns [`RpcError`] if reading the PipeWire graph or updating stream metadata fails.
    pub fn reconcile_streams(&mut self) -> Result<usize, RpcError> {
        self.apply_routing_rules()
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
                let mut nodes: Vec<NodeInfo> = snap
                    .nodes
                    .iter()
                    .map(|n| convert_node(n, &snap.ports))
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
            method::GRAPH_LINK => {
                let p: LinkParams = parse_params(params)?;
                if !p.port_pairs.is_empty() {
                    return Err(RpcError::new(
                        RpcErrorCode::INVALID_PARAMS,
                        "explicit port_pairs linking is not supported by the current PipeWire backend",
                    ));
                }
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
                    None
                };
                let rev = self.bump_revision();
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
                Ok((Value::Null, events))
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
                let cfg = self.export_profile_config()?;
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
                        engine.apply_profile_config(
                            Some(p.name.clone()),
                            &profile,
                            GainCeilingPolicy::Reject,
                        )?;
                        Ok(Value::Null)
                    },
                )
            }
            method::PROFILE_DELETE => {
                let p: ProfileNameParams = parse_params(params)?;
                let deleted_config = self.store.load_profile(&p.name).map_err(map_cfg_err)?;
                let before = self.snapshot_engine_state();
                self.store.delete_profile(&p.name).map_err(map_cfg_err)?;
                if self.state.active_profile.as_deref() == Some(p.name.as_str()) {
                    self.state.active_profile = None;
                }
                let after = self.state.clone();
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
                );
                Ok((
                    Value::Null,
                    vec![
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
                    ],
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
        let before = self.snapshot_engine_state();
        let value = match op(self) {
            Ok(v) => v,
            Err(err) => {
                self.reconcile_rollback(&before);
                return Err(err);
            }
        };
        let after = self.state.clone();
        let rev = self.bump_revision();
        let entry = self
            .history
            .record(rev, source, label, before, after, coalesce_key, None);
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

        let before = self.snapshot_engine_state();
        for op in batch.operations {
            if let Err(err) = self.apply_batch_op(&op.method, op.params) {
                // Roll back state, virtual nodes, stream targets, and hardware volumes on any failure.
                self.reconcile_rollback(&before);
                return Err(err);
            }
        }

        let after = self.state.clone();
        let affected_topics = diff_state_topics(&before, &after);
        let rev = self.bump_revision();
        let entry = self
            .history
            .record(rev, source, batch.label, before, after, None, None);
        let val = serde_json::to_value(&entry)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        let mut events: Vec<EventNotification> = affected_topics
            .into_iter()
            .map(|topic| {
                make_event(
                    rev,
                    topic,
                    source,
                    serde_json::json!({ "batch": entry.label }),
                )
            })
            .collect();
        events.push(make_event(rev, EventTopic::History, source, val.clone()));
        Ok((val, events))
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
        let before_all = self.state.clone();
        let mut undone_records: Vec<UndoRecord> = Vec::new();
        let mut touched_profile_disk = false;
        for _ in 0..count.max(1) {
            let Some(record) = self.history.pop_undo() else {
                break;
            };
            if let Some(ProfileDiskOp::Deleted { name, config }) = &record.disk_op {
                if let Err(err) = self.store.save_profile(name, config).map_err(map_cfg_err) {
                    self.history.push_undo(record);
                    // Roll back any prefix already undone in this multi-step request.
                    while let Some(prev) = undone_records.pop() {
                        if let Some(ProfileDiskOp::Deleted {
                            name: prev_name, ..
                        }) = &prev.disk_op
                        {
                            drop(self.store.delete_profile(prev_name));
                        }
                        drop(self.reconcile_transition(
                            &prev.before,
                            &prev.after,
                            ReconcileErrorMode::BestEffort,
                        ));
                        self.history.push_undo(prev);
                    }
                    return Err(err);
                }
                touched_profile_disk = true;
            }
            drop(self.reconcile_transition(
                &record.after,
                &record.before,
                ReconcileErrorMode::BestEffort,
            ));
            undone_records.push(record);
        }
        if undone_records.is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::NOTHING_TO_UNDO,
                "undo stack is empty",
            ));
        }
        let mut undone = Vec::with_capacity(undone_records.len());
        for record in undone_records {
            undone.push(record.entry.clone());
            self.history.push_redo(record);
        }
        let mut affected_topics = diff_state_topics(&before_all, &self.state);
        if touched_profile_disk && !affected_topics.contains(&EventTopic::Profile) {
            affected_topics.push(EventTopic::Profile);
        }
        let rev = self.bump_revision();
        let val = serde_json::to_value(&undone)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        let mut events: Vec<EventNotification> = affected_topics
            .into_iter()
            .map(|topic| make_event(rev, topic, source, serde_json::json!({ "undo": undone })))
            .collect();
        events.push(make_event(rev, EventTopic::History, source, val.clone()));
        Ok((val, events))
    }

    fn execute_redo(
        &mut self,
        source: ClientSource,
        count: usize,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        let before_all = self.state.clone();
        let mut redone_records: Vec<UndoRecord> = Vec::new();
        let mut touched_profile_disk = false;
        for _ in 0..count.max(1) {
            let Some(record) = self.history.pop_redo() else {
                break;
            };
            if let Some(ProfileDiskOp::Deleted { name, .. }) = &record.disk_op {
                if let Err(err) = self.store.delete_profile(name).map_err(map_cfg_err) {
                    self.history.push_redo(record);
                    // Roll back any prefix already redone in this multi-step request.
                    while let Some(prev) = redone_records.pop() {
                        if let Some(ProfileDiskOp::Deleted {
                            name: prev_name,
                            config: prev_cfg,
                        }) = &prev.disk_op
                        {
                            drop(self.store.save_profile(prev_name, prev_cfg));
                        }
                        drop(self.reconcile_transition(
                            &prev.after,
                            &prev.before,
                            ReconcileErrorMode::BestEffort,
                        ));
                        self.history.push_redo(prev);
                    }
                    return Err(err);
                }
                touched_profile_disk = true;
            }
            drop(self.reconcile_transition(
                &record.before,
                &record.after,
                ReconcileErrorMode::BestEffort,
            ));
            redone_records.push(record);
        }
        if redone_records.is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::NOTHING_TO_UNDO,
                "redo stack is empty",
            ));
        }
        let mut redone = Vec::with_capacity(redone_records.len());
        for record in redone_records {
            redone.push(record.entry.clone());
            self.history.push_undo(record);
        }
        let mut affected_topics = diff_state_topics(&before_all, &self.state);
        if touched_profile_disk && !affected_topics.contains(&EventTopic::Profile) {
            affected_topics.push(EventTopic::Profile);
        }
        let rev = self.bump_revision();
        let val = serde_json::to_value(&redone)
            .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
        let mut events: Vec<EventNotification> = affected_topics
            .into_iter()
            .map(|topic| make_event(rev, topic, source, serde_json::json!({ "redo": redone })))
            .collect();
        events.push(make_event(rev, EventTopic::History, source, val.clone()));
        Ok((val, events))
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
        if let Some(node_id) = self.state.virtual_nodes.get(pos).and_then(|n| n.node_id) {
            self.backend
                .destroy_virtual_node(PwNodeId(node_id.0))
                .map_err(map_pw_err)?;
        }
        self.state.virtual_nodes.remove(pos);
        Ok(Value::Null)
    }

    fn op_assign_app(&mut self, p: &AssignAppParams) -> Result<Value, RpcError> {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let pw_target = self.resolve_target_pw_name(&p.target, &snap)?;

        self.backend
            .set_stream_target_object(PwNodeId(p.app_node_id.0), Some(&pw_target))
            .map_err(map_pw_err)?;
        self.state
            .stream_targets
            .insert(p.app_node_id, Some(pw_target));

        if p.remember
            && let Some(stream) = snap.node(PwNodeId(p.app_node_id.0))
        {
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
            if let Some(existing) = self
                .state
                .rules
                .iter_mut()
                .find(|r| r.match_field == field && r.pattern.eq_ignore_ascii_case(&pattern))
            {
                existing.target.clone_from(&p.target);
            } else {
                let id = self.alloc_rule_id();
                self.state.rules.push(RoutingRule {
                    id,
                    match_field: field,
                    pattern,
                    target: p.target.clone(),
                });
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
        self.apply_routing_rules()?;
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
        match self.resolve_mixer_target(&p.target)? {
            MixerTarget::Virtual(idx) => {
                let node_id = if let Some(node) = self.state.virtual_nodes.get_mut(idx) {
                    node.gain_db = p.gain_db;
                    node.node_id
                } else {
                    None
                };
                if let Some(node_id) = node_id {
                    self.backend
                        .set_node_volume(PwNodeId(node_id.0), Some(p.gain_db.get()), None)
                        .map_err(map_pw_err)?;
                }
            }
            MixerTarget::Hardware(node_id) => {
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let current_muted = snap
                    .node(PwNodeId(node_id.0))
                    .ok_or_else(|| {
                        RpcError::new(RpcErrorCode::NOT_FOUND, format!("node {node_id} not found"))
                    })?
                    .muted;
                self.backend
                    .set_node_volume(PwNodeId(node_id.0), Some(p.gain_db.get()), None)
                    .map_err(map_pw_err)?;
                self.state
                    .hardware_volumes
                    .insert(node_id, (p.gain_db, current_muted));
            }
        }
        Ok(Value::Null)
    }

    fn op_set_pan(&mut self, p: &SetPanParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.pan = p.pan;
        Ok(Value::Null)
    }

    fn op_set_mute(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
        match self.resolve_mixer_target(&p.target)? {
            MixerTarget::Virtual(idx) => {
                let (next, node_id) = if let Some(node) = self.state.virtual_nodes.get_mut(idx) {
                    let next = apply_toggle(node.muted, p.action);
                    node.muted = next;
                    (next, node.node_id)
                } else {
                    return Err(RpcError::new(
                        RpcErrorCode::NOT_FOUND,
                        format!("virtual node {:?} not found", p.target),
                    ));
                };
                if let Some(node_id) = node_id {
                    self.backend
                        .set_node_volume(PwNodeId(node_id.0), None, Some(next))
                        .map_err(map_pw_err)?;
                }
            }
            MixerTarget::Hardware(node_id) => {
                let snap = self.backend.snapshot().map_err(map_pw_err)?;
                let pw_node = snap.node(PwNodeId(node_id.0)).ok_or_else(|| {
                    RpcError::new(RpcErrorCode::NOT_FOUND, format!("node {node_id} not found"))
                })?;
                let next = apply_toggle(pw_node.muted, p.action);
                let current_gain = Decibels::new(pw_node.gain_db).unwrap_or(Decibels::ZERO);
                self.backend
                    .set_node_volume(PwNodeId(node_id.0), None, Some(next))
                    .map_err(map_pw_err)?;
                self.state
                    .hardware_volumes
                    .insert(node_id, (current_gain, next));
            }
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
        let mut seen = HashSet::with_capacity(p.slot_ids.len());
        for id in &p.slot_ids {
            if !seen.insert(id.as_str()) {
                return Err(RpcError::new(
                    RpcErrorCode::INVALID_PARAMS,
                    format!("duplicate dsp slot {id:?} in slot_ids"),
                ));
            }
            if !node.dsp_chain.iter().any(|s| &s.slot_id == id) {
                return Err(RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("dsp slot {id:?} not found"),
                ));
            }
        }
        let mut reordered = Vec::with_capacity(node.dsp_chain.len());
        for id in &p.slot_ids {
            if let Some(pos) = node.dsp_chain.iter().position(|s| &s.slot_id == id) {
                reordered.push(node.dsp_chain.remove(pos));
            }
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

    fn snapshot_engine_state(&self) -> EngineState {
        let mut snap_state = self.state.clone();
        if let Ok(graph) = self.backend.snapshot() {
            for node in &graph.nodes {
                let id = NodeId(node.id.0);
                if matches!(
                    node.media_class,
                    MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
                ) {
                    snap_state
                        .stream_targets
                        .insert(id, node.target_object.clone());
                } else if !node.klang_managed {
                    let gain = Decibels::new(node.gain_db).unwrap_or(Decibels::ZERO);
                    snap_state.hardware_volumes.insert(id, (gain, node.muted));
                }
            }
            let mut links = Vec::new();
            let mut seen = HashSet::new();
            for link in &graph.links {
                if let (Some(out_node), Some(in_node)) =
                    (graph.node(link.output_node), graph.node(link.input_node))
                    && (out_node.klang_managed || in_node.klang_managed)
                {
                    let pair = (out_node.name.clone(), in_node.name.clone());
                    if seen.insert(pair.clone()) {
                        links.push(pair);
                    }
                }
            }
            snap_state.virtual_links = links;
        }
        snap_state
    }

    fn resolve_target_pw_name_opt(&self, target: &str, snap: &GraphSnapshot) -> Option<String> {
        if let Some(v) = self.state.virtual_nodes.iter().find(|n| n.id == target) {
            return Some(virtual_pw_name(v.kind, &v.id));
        }
        if let Ok(raw_id) = target.parse::<u32>() {
            return snap.node(PwNodeId(raw_id)).map(|n| n.name.clone());
        }
        snap.node_by_name(target).map(|n| n.name.clone())
    }

    fn resolve_target_pw_name(
        &self,
        target: &str,
        snap: &GraphSnapshot,
    ) -> Result<String, RpcError> {
        self.resolve_target_pw_name_opt(target, snap)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("target node {target:?} not found"),
                )
            })
    }

    fn resolve_mixer_target(&self, target: &str) -> Result<MixerTarget, RpcError> {
        if let Some(pos) = self.state.virtual_nodes.iter().position(|n| n.id == target) {
            return Ok(MixerTarget::Virtual(pos));
        }
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        if let Ok(raw_id) = target.parse::<u32>() {
            let nid = NodeId(raw_id);
            if let Some(pos) = self
                .state
                .virtual_nodes
                .iter()
                .position(|n| n.node_id == Some(nid))
            {
                return Ok(MixerTarget::Virtual(pos));
            }
            if snap.node(PwNodeId(raw_id)).is_some() {
                return Ok(MixerTarget::Hardware(nid));
            }
        } else if let Some(node) = snap.node_by_name(target) {
            let nid = NodeId(node.id.0);
            if let Some(pos) = self
                .state
                .virtual_nodes
                .iter()
                .position(|n| n.node_id == Some(nid))
            {
                return Ok(MixerTarget::Virtual(pos));
            }
            return Ok(MixerTarget::Hardware(nid));
        }
        Err(RpcError::new(
            RpcErrorCode::NOT_FOUND,
            format!("node {target:?} not found"),
        ))
    }

    fn apply_routing_rules(&mut self) -> Result<usize, RpcError> {
        if self.state.rules.is_empty() {
            return Ok(0);
        }
        let pw_rules: Vec<MatchRule> = self
            .state
            .rules
            .iter()
            .map(|r| MatchRule {
                field: match r.match_field {
                    RuleMatchField::Binary => RuleField::Binary,
                    RuleMatchField::AppName => RuleField::AppName,
                    RuleMatchField::MediaRole => RuleField::MediaRole,
                },
                pattern: r.pattern.clone(),
                target: r.target.clone(),
            })
            .collect();

        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let mut updates = Vec::new();
        for node in &snap.nodes {
            if !matches!(
                node.media_class,
                MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
            ) {
                continue;
            }
            if let Some(rule_target) = match_stream_to_target(node, &pw_rules)
                && let Some(pw_target) = self.resolve_target_pw_name_opt(rule_target, &snap)
                && node.target_object.as_deref() != Some(pw_target.as_str())
            {
                updates.push((node.id, pw_target));
            }
        }

        for (stream_id, pw_target) in &updates {
            self.backend
                .set_stream_target_object(*stream_id, Some(pw_target))
                .map_err(map_pw_err)?;
            self.state
                .stream_targets
                .insert(NodeId(stream_id.0), Some(pw_target.clone()));
        }
        Ok(updates.len())
    }

    fn reconcile_rollback(&mut self, before: &EngineState) {
        let current = self.state.clone();
        drop(self.reconcile_transition(&current, before, ReconcileErrorMode::BestEffort));
    }

    fn reconcile_transition(
        &mut self,
        from: &EngineState,
        to: &EngineState,
        error_mode: ReconcileErrorMode,
    ) -> Result<(), RpcError> {
        let preserve_active = from.active_profile == to.active_profile;
        let current_active = self.state.active_profile.clone();
        let ceiling = self.gain_ceiling();

        // Destroy existing Klang virtual nodes not present in `to`, or whose kind/channels changed.
        for current in &self.state.virtual_nodes {
            let compatible = to.virtual_nodes.iter().any(|d| {
                d.id == current.id && d.kind == current.kind && d.channels == current.channels
            });
            if !compatible && let Some(node_id) = current.node_id {
                drop(self.backend.destroy_virtual_node(PwNodeId(node_id.0)));
            }
        }

        let mut next = to.clone();
        if preserve_active {
            next.active_profile = current_active;
        }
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
                let res = self.backend.create_virtual_node(&VirtualNodeSpec {
                    node_name: pw_name,
                    description: vnode.label.clone(),
                    kind: convert_virtual_kind(vnode.kind),
                    channels: vnode.channels,
                });
                match (res, error_mode) {
                    (Ok(id), _) => Some(NodeId(id.0)),
                    (Err(err), ReconcileErrorMode::Strict) => return Err(map_pw_err(err)),
                    (Err(_), ReconcileErrorMode::BestEffort) => None,
                }
            };
            vnode.node_id = live_id;
            if let Some(id) = live_id {
                let clamped_gain = vnode.gain_db.get().min(ceiling);
                drop(self.backend.set_node_volume(
                    PwNodeId(id.0),
                    Some(clamped_gain),
                    Some(vnode.muted),
                ));
            }
        }

        // Restore PipeWire links involving Klang virtual nodes (e.g. after undoing virtual.delete).
        if !to.virtual_links.is_empty()
            && let Ok(snap) = self.backend.snapshot()
        {
            for (out_name, in_name) in &to.virtual_links {
                if let (Some(out_node), Some(in_node)) =
                    (snap.node_by_name(out_name), snap.node_by_name(in_name))
                {
                    drop(self.backend.link_nodes(out_node.id, in_node.id));
                }
            }
        }

        // Restore stream `target.object` metadata for any streams touched by this transition.
        let mut changed_streams = HashSet::new();
        for (id, val) in &from.stream_targets {
            if to.stream_targets.get(id) != Some(val) {
                changed_streams.insert(*id);
            }
        }
        for (id, val) in &to.stream_targets {
            if from.stream_targets.get(id) != Some(val) {
                changed_streams.insert(*id);
            }
        }
        for stream_id in changed_streams {
            let desired_target = to.stream_targets.get(&stream_id).and_then(Option::as_deref);
            drop(
                self.backend
                    .set_stream_target_object(PwNodeId(stream_id.0), desired_target),
            );
        }

        // Restore hardware node volumes for any non-virtual nodes touched by this transition.
        let mut changed_hw = HashSet::new();
        for (id, val) in &from.hardware_volumes {
            if to.hardware_volumes.get(id) != Some(val) {
                changed_hw.insert(*id);
            }
        }
        for (id, val) in &to.hardware_volumes {
            if from.hardware_volumes.get(id) != Some(val) {
                changed_hw.insert(*id);
            }
        }
        for node_id in changed_hw {
            if let Some(&(gain_db, muted)) = to.hardware_volumes.get(&node_id) {
                let clamped_gain = gain_db.get().min(ceiling);
                drop(self.backend.set_node_volume(
                    PwNodeId(node_id.0),
                    Some(clamped_gain),
                    Some(muted),
                ));
            }
        }

        self.state = next;
        Ok(())
    }

    fn apply_profile_config(
        &mut self,
        name: Option<String>,
        profile: &ProfileConfig,
        ceiling_policy: GainCeilingPolicy,
    ) -> Result<(), RpcError> {
        let ceiling = self.gain_ceiling();
        let mut desired = EngineState {
            active_profile: name,
            virtual_nodes: Vec::with_capacity(profile.virtual_nodes.len()),
            rules: Vec::with_capacity(profile.rules.len()),
            stream_targets: self.state.stream_targets.clone(),
            hardware_volumes: self.state.hardware_volumes.clone(),
            virtual_links: Vec::new(),
        };

        for v in &profile.virtual_nodes {
            let raw_gain = Decibels::new(v.gain_db).unwrap_or(Decibels::ZERO);
            let gain_db = match ceiling_policy {
                GainCeilingPolicy::Reject => {
                    self.check_gain_ceiling(raw_gain)?;
                    raw_gain
                }
                GainCeilingPolicy::Clamp => {
                    Decibels::new(raw_gain.get().min(ceiling)).unwrap_or(Decibels::ZERO)
                }
            };

            let mut sends = BTreeMap::new();
            for (k, &db) in &v.sends {
                if let Ok(raw_send) = Decibels::new(db) {
                    let send_gain = match ceiling_policy {
                        GainCeilingPolicy::Reject => {
                            self.check_gain_ceiling(raw_send)?;
                            raw_send
                        }
                        GainCeilingPolicy::Clamp => {
                            Decibels::new(raw_send.get().min(ceiling)).unwrap_or(Decibels::ZERO)
                        }
                    };
                    sends.insert(k.clone(), send_gain);
                }
            }

            let mut dsp_chain = Vec::with_capacity(v.dsp_chain.len());
            for slot_cfg in &v.dsp_chain {
                dsp_chain.push(dsp_slot_from_config(slot_cfg)?);
            }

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
                gain_db,
                pan: Pan::new(v.pan).unwrap_or(Pan::CENTER),
                muted: v.muted,
                solo: v.solo,
                mono: v.mono,
                sends,
                dsp_chain,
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

        let error_mode = match ceiling_policy {
            GainCeilingPolicy::Reject => ReconcileErrorMode::Strict,
            GainCeilingPolicy::Clamp => ReconcileErrorMode::BestEffort,
        };
        let current = self.state.clone();
        self.reconcile_transition(&current, &desired, error_mode)?;
        self.state.active_profile = desired.active_profile;
        match ceiling_policy {
            GainCeilingPolicy::Reject => {
                self.apply_routing_rules()?;
            }
            GainCeilingPolicy::Clamp => {
                drop(self.apply_routing_rules());
            }
        }
        Ok(())
    }

    fn export_profile_config(&self) -> Result<ProfileConfig, RpcError> {
        let mut virtual_nodes = Vec::with_capacity(self.state.virtual_nodes.len());
        for v in &self.state.virtual_nodes {
            let mut dsp_chain = Vec::with_capacity(v.dsp_chain.len());
            for slot in &v.dsp_chain {
                dsp_chain.push(dsp_slot_to_config(slot)?);
            }
            virtual_nodes.push(VirtualNodeConfig {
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
                dsp_chain,
            });
        }
        Ok(ProfileConfig {
            virtual_nodes,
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
        })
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
            nodes: snap
                .nodes
                .iter()
                .map(|n| convert_node(n, &snap.ports))
                .collect(),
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
                let target_node_id = if n.media_class == MediaClass::StreamInputAudio {
                    snap.links
                        .iter()
                        .find(|l| l.input_node == n.id)
                        .map(|l| NodeId(l.output_node.0))
                } else {
                    snap.links
                        .iter()
                        .find(|l| l.output_node == n.id)
                        .map(|l| NodeId(l.input_node.0))
                };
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

    fn gain_ceiling(&self) -> f32 {
        self.global.max_gain_db.min(Decibels::HARD_MAX_GAIN.get())
    }

    fn check_gain_ceiling(&self, gain: Decibels) -> Result<(), RpcError> {
        let ceiling = self.gain_ceiling();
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
        loop {
            let id = format!("rule-{}", self.next_rule_seq);
            self.next_rule_seq += 1;
            if !self.state.rules.iter().any(|r| r.id == id) {
                return id;
            }
        }
    }

    fn alloc_slot_id(&mut self) -> String {
        loop {
            let id = format!("slot-{}", self.next_slot_seq);
            self.next_slot_seq += 1;
            if !self
                .state
                .virtual_nodes
                .iter()
                .any(|n| n.dsp_chain.iter().any(|s| s.slot_id == id))
            {
                return id;
            }
        }
    }
}

fn diff_state_topics(before: &EngineState, after: &EngineState) -> Vec<EventTopic> {
    let mut topics = Vec::new();

    let virtual_changed = before.virtual_nodes.len() != after.virtual_nodes.len()
        || before
            .virtual_nodes
            .iter()
            .zip(&after.virtual_nodes)
            .any(|(a, b)| {
                a.id != b.id
                    || a.label != b.label
                    || a.kind != b.kind
                    || a.channels != b.channels
                    || a.color != b.color
            });
    if virtual_changed {
        topics.push(EventTopic::Virtual);
    }

    let mixer_changed = before.hardware_volumes != after.hardware_volumes
        || before.virtual_nodes.iter().any(|a| {
            after
                .virtual_nodes
                .iter()
                .find(|b| b.id == a.id)
                .is_some_and(|b| {
                    a.gain_db != b.gain_db
                        || a.pan != b.pan
                        || a.muted != b.muted
                        || a.solo != b.solo
                        || a.mono != b.mono
                        || a.sends != b.sends
                })
        })
        || after.virtual_nodes.iter().any(|b| {
            !before.virtual_nodes.iter().any(|a| a.id == b.id)
                && (b.gain_db != Decibels::ZERO
                    || b.pan != Pan::CENTER
                    || b.muted
                    || b.solo
                    || b.mono
                    || !b.sends.is_empty())
        });
    if mixer_changed {
        topics.push(EventTopic::Mixer);
    }

    let dsp_changed = before.virtual_nodes.iter().any(|a| {
        after
            .virtual_nodes
            .iter()
            .find(|b| b.id == a.id)
            .is_some_and(|b| a.dsp_chain != b.dsp_chain)
    }) || after
        .virtual_nodes
        .iter()
        .any(|b| !before.virtual_nodes.iter().any(|a| a.id == b.id) && !b.dsp_chain.is_empty());
    if dsp_changed {
        topics.push(EventTopic::Dsp);
    }

    if before.rules != after.rules || before.stream_targets != after.stream_targets {
        topics.push(EventTopic::Route);
    }

    if before.active_profile != after.active_profile {
        topics.push(EventTopic::Profile);
    }

    topics
}

fn dsp_slot_to_config(slot: &DspSlot) -> Result<DspSlotConfig, RpcError> {
    let value = toml::Value::try_from(&slot.effect)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
    let toml::Value::Table(mut params) = value else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "DSP effect did not serialize to a TOML table",
        ));
    };
    let Some(toml::Value::String(effect)) = params.remove("type") else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "DSP effect missing type discriminator",
        ));
    };
    Ok(DspSlotConfig {
        slot_id: slot.slot_id.clone(),
        effect,
        bypassed: slot.bypassed,
        params,
    })
}

fn dsp_slot_from_config(cfg: &DspSlotConfig) -> Result<DspSlot, RpcError> {
    let mut table = cfg.params.clone();
    table.insert("type".to_owned(), toml::Value::String(cfg.effect.clone()));
    let effect: DspEffectParams = toml::Value::Table(table).try_into().map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("invalid DSP slot {:?} ({}): {err}", cfg.slot_id, cfg.effect),
        )
    })?;
    Ok(DspSlot {
        slot_id: cfg.slot_id.clone(),
        bypassed: cfg.bypassed,
        effect,
    })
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

fn convert_node(n: &klang_pw::PwNode, ports: &[klang_pw::PwPort]) -> NodeInfo {
    let in_count = ports
        .iter()
        .filter(|p| p.node_id == n.id && p.direction == PwPortDirection::Input)
        .count();
    let out_count = ports
        .iter()
        .filter(|p| p.node_id == n.id && p.direction == PwPortDirection::Output)
        .count();
    let max_ports = in_count.max(out_count);
    let channels = if max_ports == 0 {
        2
    } else {
        u16::try_from(max_ports).unwrap_or(u16::MAX)
    };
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
        channels,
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
        ConfigError::InvalidName { .. }
        | ConfigError::Validation(_)
        | ConfigError::ReadOnly { .. } => {
            RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string())
        }
        ConfigError::Io { .. } | ConfigError::Parse { .. } | ConfigError::Serialize(_) => {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string())
        }
    }
}
