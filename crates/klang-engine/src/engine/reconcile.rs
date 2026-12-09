//! PipeWire state reconciliation, target resolution, routing rules, and profile import/export.

use std::collections::{BTreeMap, HashSet};
use std::hash::Hash;

use klang_config::{
    DeviceFxConfig, ProfileConfig, RoutingRuleConfig, RuleMatchFieldConfig, VirtualNodeConfig,
    VirtualNodeKindConfig,
};
use klang_protocol::{
    Decibels, NodeId, Pan, RoutingRule, RpcError, RpcErrorCode, RuleMatchField, VirtualNodeInfo,
    VirtualNodeKind,
};
use klang_pw::{
    GraphSnapshot, MatchRule, MediaClass, NodeId as PwNodeId, RuleField, VirtualNodeSpec,
    match_stream_to_target,
};
use tracing::warn;

use super::convert::{
    convert_virtual_kind, dsp_slot_from_config, dsp_slot_to_config, map_pw_err, virtual_pw_name,
};
use super::{GainCeilingPolicy, KlangEngine, MixerTarget, ReconcileErrorMode};
use crate::state::EngineState;

const fn stream_compatible_with_target(stream_class: MediaClass, target_class: MediaClass) -> bool {
    match stream_class {
        MediaClass::StreamOutputAudio => {
            matches!(
                target_class,
                MediaClass::AudioSink | MediaClass::VirtualSink
            )
        }
        MediaClass::StreamInputAudio => matches!(
            target_class,
            MediaClass::AudioSource | MediaClass::VirtualSource
        ),
        MediaClass::AudioSink
        | MediaClass::AudioSource
        | MediaClass::VirtualSink
        | MediaClass::VirtualSource => false,
    }
}

impl KlangEngine {
    pub(super) fn snapshot_engine_state(&self) -> EngineState {
        let mut snap_state = self.state.clone();
        snap_state.stream_targets.clear();
        snap_state.hardware_volumes.clear();
        if let Ok(graph) = self.backend.snapshot() {
            let mut links = Vec::new();
            let mut seen = HashSet::new();
            for link in &graph.links {
                if self
                    .managed_send_links
                    .values()
                    .any(|&(src, dst)| src == link.output_node && dst == link.input_node)
                {
                    continue;
                }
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

    pub(super) fn resolve_target_pw_info_opt(
        &self,
        target: &str,
        snap: &GraphSnapshot,
    ) -> Option<(String, MediaClass)> {
        if let Some(v) = self.state.virtual_nodes.iter().find(|n| n.id == target) {
            let class = match v.kind {
                VirtualNodeKind::Sink => MediaClass::VirtualSink,
                VirtualNodeKind::Source => MediaClass::VirtualSource,
            };
            return Some((virtual_pw_name(v.kind, &v.id), class));
        }
        if let Some(resolved) = self.resolve_device_alias(target, snap) {
            return Some((resolved.node_name, resolved.media_class));
        }
        if let Ok(raw_id) = target.parse::<u32>() {
            return snap
                .node(PwNodeId(raw_id))
                .map(|n| (n.name.clone(), n.media_class));
        }
        snap.node_by_name(target)
            .map(|n| (n.name.clone(), n.media_class))
    }

    pub(super) fn resolve_target_pw_name(
        &self,
        target: &str,
        snap: &GraphSnapshot,
    ) -> Result<String, RpcError> {
        self.resolve_target_pw_info_opt(target, snap)
            .map(|(name, _)| name)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("target node {target:?} not found"),
                )
            })
    }

    pub(super) fn resolve_mixer_target(&self, target: &str) -> Result<MixerTarget, RpcError> {
        if let Some(pos) = self.state.virtual_nodes.iter().position(|n| n.id == target) {
            return Ok(MixerTarget::Virtual(pos));
        }
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        if let Some(resolved) = self.resolve_device_alias(target, &snap) {
            return Ok(MixerTarget::Hardware(resolved.node_id));
        }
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

    pub(super) fn apply_routing_rules(&mut self) -> Result<usize, RpcError> {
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
                && let Some((pw_target, target_class)) =
                    self.resolve_target_pw_info_opt(rule_target, &snap)
                && stream_compatible_with_target(node.media_class, target_class)
                && node.target_object.as_deref() != Some(pw_target.as_str())
            {
                updates.push((
                    node.id,
                    node.name.clone(),
                    node.target_object.clone(),
                    pw_target,
                ));
            }
        }

        for (stream_id, stream_name, old_target, pw_target) in &updates {
            self.backend
                .set_stream_target_object(*stream_id, Some(pw_target))
                .map_err(map_pw_err)?;
            self.record_stream_touch(
                NodeId(stream_id.0),
                stream_name,
                old_target.clone(),
                Some(pw_target.clone()),
            );
        }
        Ok(updates.len())
    }

    pub(super) fn reconcile_rollback(&mut self, before: &EngineState) {
        let mut current = self.state.clone();
        current.stream_targets = std::mem::take(&mut self.tx_log.after_streams);
        current.hardware_volumes = std::mem::take(&mut self.tx_log.after_hw);

        let mut target = before.clone();
        target.stream_targets = std::mem::take(&mut self.tx_log.before_streams);
        target.hardware_volumes = std::mem::take(&mut self.tx_log.before_hw);

        if let Err(err) =
            self.reconcile_transition(&current, &target, ReconcileErrorMode::BestEffort)
        {
            warn!(error = %err.message, "rollback reconciliation encountered errors");
        }
    }

    pub(super) fn reconcile_transition(
        &mut self,
        from: &EngineState,
        to: &EngineState,
        error_mode: ReconcileErrorMode,
    ) -> Result<(), RpcError> {
        let preserve_active = from.active_profile == to.active_profile;
        let current_active = self.state.active_profile.clone();
        let ceiling = self.gain_ceiling();

        let mut destroyed_ids = HashSet::new();
        for current in &self.state.virtual_nodes {
            let compatible = to.virtual_nodes.iter().any(|d| {
                d.id == current.id && d.kind == current.kind && d.channels == current.channels
            });
            if !compatible && let Some(node_id) = current.node_id {
                destroyed_ids.insert(node_id);
                if let Err(err) = self.backend.destroy_virtual_node(PwNodeId(node_id.0)) {
                    warn!(node_id = node_id.0, error = %err, "failed to destroy virtual node during reconcile");
                }
            }
        }

        let mut next = to.clone();
        if preserve_active {
            next.active_profile = current_active;
        }
        let pre_snap = self.backend.snapshot().ok();
        for vnode in &mut next.virtual_nodes {
            let pw_name = virtual_pw_name(vnode.kind, &vnode.id);
            let existing_id = pre_snap.as_ref().and_then(|snap| {
                snap.node_by_name(&pw_name).and_then(|n| {
                    let nid = NodeId(n.id.0);
                    (n.klang_managed && !destroyed_ids.contains(&nid)).then_some(nid)
                })
            });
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
                    (Err(err), ReconcileErrorMode::BestEffort) => {
                        warn!(virtual_id = %vnode.id, error = %err, "failed to recreate virtual node");
                        None
                    }
                }
            };
            vnode.node_id = live_id;
            if let Some(id) = live_id {
                let clamped_gain = vnode.gain_db.get().min(ceiling);
                if let Err(err) = self.backend.set_node_volume(
                    PwNodeId(id.0),
                    Some(clamped_gain),
                    Some(vnode.muted),
                ) {
                    warn!(node_id = id.0, error = %err, "failed to restore virtual node volume");
                }
            }
        }

        self.restore_links_and_overrides(from, to, ceiling);

        next.stream_targets.clear();
        next.hardware_volumes.clear();
        self.state = next;
        Ok(())
    }

    fn restore_links_and_overrides(&mut self, from: &EngineState, to: &EngineState, ceiling: f32) {
        let post_snap = if !to.virtual_links.is_empty()
            || !from.stream_targets.is_empty()
            || !to.stream_targets.is_empty()
        {
            self.backend.snapshot().ok()
        } else {
            None
        };

        if let Some(ref snap) = post_snap {
            for (out_name, in_name) in &to.virtual_links {
                if let (Some(out_node), Some(in_node)) =
                    (snap.node_by_name(out_name), snap.node_by_name(in_name))
                    && let Err(err) = self.backend.link_nodes(out_node.id, in_node.id)
                {
                    warn!(out_name, in_name, error = %err, "failed to restore virtual link");
                }
            }
        }

        for stream_id in changed_map_keys(&from.stream_targets, &to.stream_targets) {
            let expected_name = to
                .stream_targets
                .get(&stream_id)
                .or_else(|| from.stream_targets.get(&stream_id))
                .map(|r| r.node_name.as_str());
            if let Some(ref snap) = post_snap {
                let still_same_stream = snap
                    .node(PwNodeId(stream_id.0))
                    .is_some_and(|n| expected_name.is_none_or(|name| n.name == name));
                if !still_same_stream {
                    continue;
                }
            }
            let desired_target = to
                .stream_targets
                .get(&stream_id)
                .and_then(|r| r.target.as_deref());
            if let Err(err) = self
                .backend
                .set_stream_target_object(PwNodeId(stream_id.0), desired_target)
            {
                warn!(stream_id = stream_id.0, error = %err, "failed to restore stream target");
            }
        }

        for node_id in changed_map_keys(&from.hardware_volumes, &to.hardware_volumes) {
            if let Some(&(gain_db, muted)) = to.hardware_volumes.get(&node_id) {
                let clamped_gain = gain_db.get().min(ceiling);
                if let Err(err) = self.backend.set_node_volume(
                    PwNodeId(node_id.0),
                    Some(clamped_gain),
                    Some(muted),
                ) {
                    warn!(node_id = node_id.0, error = %err, "failed to restore hardware node volume");
                }
            }
        }
    }

    pub(super) fn apply_profile_config(
        &mut self,
        name: Option<String>,
        profile: &ProfileConfig,
        ceiling_policy: GainCeilingPolicy,
    ) -> Result<(), RpcError> {
        let mut desired = EngineState {
            active_profile: name,
            virtual_nodes: Vec::with_capacity(profile.virtual_nodes.len()),
            rules: Vec::with_capacity(profile.rules.len()),
            stream_targets: BTreeMap::new(),
            hardware_volumes: BTreeMap::new(),
            virtual_links: Vec::new(),
            device_chains: BTreeMap::new(),
        };
        for device in &profile.device_fx {
            let mut chain = Vec::with_capacity(device.dsp_chain.len());
            for slot_cfg in &device.dsp_chain {
                chain.push(dsp_slot_from_config(slot_cfg)?);
            }
            if !chain.is_empty() {
                desired
                    .device_chains
                    .insert(device.node_name.clone(), chain);
            }
        }

        for v in &profile.virtual_nodes {
            let raw_gain = Decibels::new(v.gain_db).unwrap_or(Decibels::ZERO);
            let gain_db = self.enforce_gain_policy(raw_gain, ceiling_policy)?;

            let mut sends = BTreeMap::new();
            for (k, &db) in &v.sends {
                if let Ok(raw_send) = Decibels::new(db) {
                    let send_gain = self.enforce_gain_policy(raw_send, ceiling_policy)?;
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
                if let Err(err) = self.apply_routing_rules() {
                    warn!(error = %err.message, "failed to apply routing rules on startup");
                }
            }
        }
        Ok(())
    }

    fn enforce_gain_policy(
        &self,
        gain: Decibels,
        policy: GainCeilingPolicy,
    ) -> Result<Decibels, RpcError> {
        match policy {
            GainCeilingPolicy::Reject => {
                self.check_gain_ceiling(gain)?;
                Ok(gain)
            }
            GainCeilingPolicy::Clamp => {
                Ok(Decibels::new(gain.get().min(self.gain_ceiling())).unwrap_or(Decibels::ZERO))
            }
        }
    }

    pub(super) fn export_profile_config(&self) -> Result<ProfileConfig, RpcError> {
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
        let mut device_fx = Vec::with_capacity(self.state.device_chains.len());
        for (node_name, chain) in &self.state.device_chains {
            let mut dsp_chain = Vec::with_capacity(chain.len());
            for slot in chain {
                dsp_chain.push(dsp_slot_to_config(slot)?);
            }
            device_fx.push(DeviceFxConfig {
                node_name: node_name.clone(),
                dsp_chain,
            });
        }
        Ok(ProfileConfig {
            device_fx,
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
}

fn changed_map_keys<K: Copy + Eq + Hash + Ord, V: PartialEq>(
    from: &BTreeMap<K, V>,
    to: &BTreeMap<K, V>,
) -> HashSet<K> {
    let mut changed = HashSet::new();
    for (k, val) in from {
        if to.get(k) != Some(val) {
            changed.insert(*k);
        }
    }
    for (k, val) in to {
        if from.get(k) != Some(val) {
            changed.insert(*k);
        }
    }
    changed
}
