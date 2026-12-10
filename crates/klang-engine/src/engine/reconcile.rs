//! PipeWire state reconciliation, target resolution, routing rules, and profile import/export.

use std::collections::{BTreeMap, HashSet};
use std::hash::Hash;

use klang_config::{
    DeviceFxConfig, PatchbayRuleActionConfig, PatchbayRuleConfig, ProfileConfig, RoutingRuleConfig,
    RuleMatchFieldConfig, VirtualNodeConfig, VirtualNodeKindConfig,
};
use klang_protocol::{
    Decibels, NodeId, Pan, PatchbayRule, PatchbayRuleAction, RoutingRule, RpcError, RpcErrorCode,
    RuleMatchField, VirtualNodeInfo, VirtualNodeKind,
};
use klang_pw::{
    GraphSnapshot, MatchRule, MediaClass, NodeId as PwNodeId, PortDirection as PwPortDirection,
    PortId as PwPortId, RuleField, VirtualNodeSpec, glob_matches_ignore_case,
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
                    || self
                        .managed_send_trims
                        .values()
                        .any(|t| t.node_id == link.output_node || t.node_id == link.input_node)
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

    /// Reconciles persistent port-to-port patchbay connection rules (`connect` and `block`)
    /// against the live PipeWire graph. `block` rules take precedence over `connect` rules so
    /// overlapping rules never thrash.
    pub(super) fn apply_patchbay_rules(&mut self) -> Result<usize, RpcError> {
        if self.state.patchbay_rules.is_empty() {
            return Ok(0);
        }
        let rules = self.state.patchbay_rules.clone();
        let block_rules: Vec<&PatchbayRule> = rules
            .iter()
            .filter(|r| r.enabled && r.action == PatchbayRuleAction::Block)
            .collect();
        let connect_rules: Vec<&PatchbayRule> = rules
            .iter()
            .filter(|r| r.enabled && r.action == PatchbayRuleAction::Connect)
            .collect();

        let mut applied = 0_usize;
        if !block_rules.is_empty() {
            let snap = self.backend.snapshot().map_err(map_pw_err)?;
            for rule in &block_rules {
                applied += self.apply_patchbay_block_rule(&snap, rule);
            }
        }
        if !connect_rules.is_empty() {
            let snap = self.backend.snapshot().map_err(map_pw_err)?;
            let mut created_pairs: HashSet<(PwNodeId, PwPortId, PwNodeId, PwPortId)> =
                HashSet::new();
            for rule in &connect_rules {
                applied +=
                    self.apply_patchbay_connect_rule(&snap, rule, &block_rules, &mut created_pairs);
            }
        }
        Ok(applied)
    }

    fn node_matches_patchbay(&self, node: &klang_pw::PwNode, pattern: &str) -> bool {
        if node.name.starts_with("klang.send.") {
            return false;
        }
        if glob_matches_ignore_case(pattern, &node.name) {
            return true;
        }
        // Also match Klang virtual node logical IDs (e.g. "music" -> "klang.sink.music").
        self.state.virtual_nodes.iter().any(|v| {
            v.node_id == Some(NodeId(node.id.0)) && glob_matches_ignore_case(pattern, &v.id)
        })
    }

    fn port_matches_patchbay(port: &klang_pw::PwPort, pattern: Option<&str>) -> bool {
        let Some(pat) = pattern else {
            return true;
        };
        glob_matches_ignore_case(pat, &port.name)
            || port
                .channel
                .as_deref()
                .is_some_and(|ch| glob_matches_ignore_case(pat, ch))
    }

    /// Returns `true` if any enabled `Block` patchbay rule blocks all links from `src_id` to
    /// `dest_id` (used by `sync_virtual_sends` so sends do not fight active block rules).
    pub(super) fn is_node_pair_blocked_by_patchbay(
        &self,
        snap: &GraphSnapshot,
        src_id: PwNodeId,
        dest_id: PwNodeId,
    ) -> bool {
        let (Some(out_node), Some(in_node)) = (snap.node(src_id), snap.node(dest_id)) else {
            return false;
        };
        self.state.patchbay_rules.iter().any(|rule| {
            rule.enabled
                && rule.action == PatchbayRuleAction::Block
                && rule.output_port.is_none()
                && rule.input_port.is_none()
                && self.node_matches_patchbay(out_node, &rule.output_node)
                && self.node_matches_patchbay(in_node, &rule.input_node)
        })
    }

    /// Tears down existing PipeWire links matched by a removed `Connect` patchbay rule unless
    /// another remaining enabled `Connect` rule or managed send still requires them.
    pub(super) fn disconnect_links_for_removed_patchbay_rule(&mut self, removed: &PatchbayRule) {
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        let remaining_connects: Vec<&PatchbayRule> = self
            .state
            .patchbay_rules
            .iter()
            .filter(|r| r.enabled && r.action == PatchbayRuleAction::Connect)
            .collect();
        let to_destroy: Vec<klang_pw::LinkId> = snap
            .links
            .iter()
            .filter(|link| {
                let (Some(out_node), Some(in_node)) =
                    (snap.node(link.output_node), snap.node(link.input_node))
                else {
                    return false;
                };
                let out_p = snap.ports.iter().find(|p| p.id == link.output_port);
                let in_p = snap.ports.iter().find(|p| p.id == link.input_port);
                let matches_rule = |rule: &PatchbayRule| {
                    self.node_matches_patchbay(out_node, &rule.output_node)
                        && self.node_matches_patchbay(in_node, &rule.input_node)
                        && (rule.output_port.is_none()
                            || out_p.is_some_and(|p| {
                                Self::port_matches_patchbay(p, rule.output_port.as_deref())
                            }))
                        && (rule.input_port.is_none()
                            || in_p.is_some_and(|p| {
                                Self::port_matches_patchbay(p, rule.input_port.as_deref())
                            }))
                };
                if !matches_rule(removed) {
                    return false;
                }
                let kept_by_other_rule = remaining_connects.iter().any(|r| matches_rule(r));
                let kept_by_send = self
                    .managed_send_links
                    .values()
                    .any(|&(s, d)| s == link.output_node && d == link.input_node);
                !kept_by_other_rule && !kept_by_send
            })
            .map(|l| l.id)
            .collect();
        for link_id in to_destroy {
            drop(self.backend.destroy_link(link_id));
        }
    }

    fn pair_blocked_by_rules(
        &self,
        snap: &GraphSnapshot,
        out_id: PwNodeId,
        out_port: PwPortId,
        in_id: PwNodeId,
        in_port: PwPortId,
        block_rules: &[&PatchbayRule],
    ) -> bool {
        let (Some(out_node), Some(in_node)) = (snap.node(out_id), snap.node(in_id)) else {
            return false;
        };
        let out_p = snap.ports.iter().find(|p| p.id == out_port);
        let in_p = snap.ports.iter().find(|p| p.id == in_port);
        block_rules.iter().any(|rule| {
            self.node_matches_patchbay(out_node, &rule.output_node)
                && self.node_matches_patchbay(in_node, &rule.input_node)
                && (rule.output_port.is_none()
                    || out_p.is_some_and(|p| {
                        Self::port_matches_patchbay(p, rule.output_port.as_deref())
                    }))
                && (rule.input_port.is_none()
                    || in_p.is_some_and(|p| {
                        Self::port_matches_patchbay(p, rule.input_port.as_deref())
                    }))
        })
    }

    fn match_filtered_ports(
        out_ports: &[&klang_pw::PwPort],
        in_ports: &[&klang_pw::PwPort],
    ) -> Vec<(PwPortId, PwPortId)> {
        if out_ports.is_empty() || in_ports.is_empty() {
            return Vec::new();
        }
        let mut pairs = Vec::new();
        let mut used_in = HashSet::new();
        let mut unmatched_out = Vec::new();
        // Prefer matching by canonical channel label (e.g. FL -> FL, FR -> FR).
        for &op in out_ports {
            if let Some(ch) = op.channel.as_deref()
                && let Some(&ip) = in_ports
                    .iter()
                    .find(|ip| ip.channel.as_deref() == Some(ch) && !used_in.contains(&ip.id))
            {
                used_in.insert(ip.id);
                pairs.push((op.id, ip.id));
            } else {
                unmatched_out.push(op);
            }
        }
        // Deterministic positional fallback sorted by port name for unmatched ports.
        let mut remaining_in: Vec<&klang_pw::PwPort> = in_ports
            .iter()
            .copied()
            .filter(|ip| !used_in.contains(&ip.id))
            .collect();
        unmatched_out.sort_by(|a, b| a.name.cmp(&b.name));
        remaining_in.sort_by(|a, b| a.name.cmp(&b.name));
        for (op, ip) in unmatched_out.into_iter().zip(remaining_in) {
            pairs.push((op.id, ip.id));
        }
        pairs
    }

    fn apply_patchbay_connect_rule(
        &mut self,
        snap: &GraphSnapshot,
        rule: &PatchbayRule,
        block_rules: &[&PatchbayRule],
        created_pairs: &mut HashSet<(PwNodeId, PwPortId, PwNodeId, PwPortId)>,
    ) -> usize {
        let out_nodes: Vec<PwNodeId> = snap
            .nodes
            .iter()
            .filter(|n| self.node_matches_patchbay(n, &rule.output_node))
            .map(|n| n.id)
            .collect();
        let in_nodes: Vec<PwNodeId> = snap
            .nodes
            .iter()
            .filter(|n| self.node_matches_patchbay(n, &rule.input_node))
            .map(|n| n.id)
            .collect();

        let mut changes = 0_usize;
        for &out_id in &out_nodes {
            for &in_id in &in_nodes {
                if out_id == in_id {
                    continue;
                }
                let candidate_pairs: Vec<(PwPortId, PwPortId)> =
                    if rule.output_port.is_some() || rule.input_port.is_some() {
                        let out_ports: Vec<&klang_pw::PwPort> = snap
                            .ports
                            .iter()
                            .filter(|p| {
                                p.node_id == out_id
                                    && p.direction == PwPortDirection::Output
                                    && Self::port_matches_patchbay(p, rule.output_port.as_deref())
                            })
                            .collect();
                        let in_ports: Vec<&klang_pw::PwPort> = snap
                            .ports
                            .iter()
                            .filter(|p| {
                                p.node_id == in_id
                                    && p.direction == PwPortDirection::Input
                                    && Self::port_matches_patchbay(p, rule.input_port.as_deref())
                            })
                            .collect();
                        Self::match_filtered_ports(&out_ports, &in_ports)
                    } else {
                        snap.match_port_pairs(out_id, in_id)
                    };

                let pairs: Vec<(PwPortId, PwPortId)> = candidate_pairs
                    .into_iter()
                    .filter(|&(op, ip)| {
                        !created_pairs.contains(&(out_id, op, in_id, ip))
                            && !snap.links.iter().any(|l| {
                                l.output_node == out_id
                                    && l.output_port == op
                                    && l.input_node == in_id
                                    && l.input_port == ip
                            })
                            && !self.pair_blocked_by_rules(snap, out_id, op, in_id, ip, block_rules)
                    })
                    .collect();

                if !pairs.is_empty() {
                    match self.backend.link_ports(out_id, in_id, &pairs) {
                        Ok(created) => {
                            for &(op, ip) in &pairs {
                                created_pairs.insert((out_id, op, in_id, ip));
                            }
                            changes += created.len();
                        }
                        Err(err) => {
                            warn!(
                                rule_id = %rule.id,
                                out = out_id.0,
                                input = in_id.0,
                                error = %err,
                                "patchbay connect rule failed to link ports"
                            );
                        }
                    }
                }
            }
        }
        changes
    }

    fn apply_patchbay_block_rule(&mut self, snap: &GraphSnapshot, rule: &PatchbayRule) -> usize {
        let mut changes = 0_usize;
        for link in &snap.links {
            let (Some(out_node), Some(in_node)) =
                (snap.node(link.output_node), snap.node(link.input_node))
            else {
                continue;
            };
            if !self.node_matches_patchbay(out_node, &rule.output_node)
                || !self.node_matches_patchbay(in_node, &rule.input_node)
            {
                continue;
            }
            let out_port_ok = rule.output_port.is_none()
                || snap
                    .ports
                    .iter()
                    .find(|p| p.id == link.output_port)
                    .is_some_and(|p| Self::port_matches_patchbay(p, rule.output_port.as_deref()));
            let in_port_ok = rule.input_port.is_none()
                || snap
                    .ports
                    .iter()
                    .find(|p| p.id == link.input_port)
                    .is_some_and(|p| Self::port_matches_patchbay(p, rule.input_port.as_deref()));
            if out_port_ok && in_port_ok {
                match self.backend.destroy_link(link.id) {
                    Ok(()) => changes += 1,
                    Err(err) => {
                        warn!(
                            rule_id = %rule.id,
                            link = link.id.0,
                            error = %err,
                            "patchbay block rule failed to destroy link"
                        );
                    }
                }
            }
        }
        changes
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

        if from.patchbay_rules != to.patchbay_rules
            && let Err(err) = self.apply_patchbay_rules()
        {
            warn!(error = %err.message, "failed to reconcile patchbay rules after transition");
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "deserializes and reconciles virtual nodes, device FX, routing rules, and patchbay rules"
    )]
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
            patchbay_rules: Vec::with_capacity(profile.patchbay_rules.len()),
            stream_targets: BTreeMap::new(),
            hardware_volumes: BTreeMap::new(),
            virtual_links: Vec::new(),
            device_chains: BTreeMap::new(),
            ab_chains: BTreeMap::new(),
        };
        for device in &profile.device_fx {
            let mut chain = Vec::with_capacity(device.dsp_chain.len());
            for slot_cfg in &device.dsp_chain {
                chain.push(dsp_slot_from_config(slot_cfg)?);
            }
            desired
                .device_chains
                .insert(device.node_name.clone(), chain);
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
        for r in &profile.patchbay_rules {
            desired.patchbay_rules.push(PatchbayRule {
                id: r.id.clone(),
                output_node: r.output_node.clone(),
                output_port: r.output_port.clone(),
                input_node: r.input_node.clone(),
                input_port: r.input_port.clone(),
                action: match r.action {
                    PatchbayRuleActionConfig::Connect => PatchbayRuleAction::Connect,
                    PatchbayRuleActionConfig::Block => PatchbayRuleAction::Block,
                },
                enabled: r.enabled,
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
                self.apply_patchbay_rules()?;
            }
            GainCeilingPolicy::Clamp => {
                if let Err(err) = self.apply_routing_rules() {
                    warn!(error = %err.message, "failed to apply routing rules on startup");
                }
                if let Err(err) = self.apply_patchbay_rules() {
                    warn!(error = %err.message, "failed to apply patchbay rules on startup");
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
            patchbay_rules: self
                .state
                .patchbay_rules
                .iter()
                .map(|r| PatchbayRuleConfig {
                    id: r.id.clone(),
                    output_node: r.output_node.clone(),
                    output_port: r.output_port.clone(),
                    input_node: r.input_node.clone(),
                    input_port: r.input_port.clone(),
                    action: match r.action {
                        PatchbayRuleAction::Connect => PatchbayRuleActionConfig::Connect,
                        PatchbayRuleAction::Block => PatchbayRuleActionConfig::Block,
                    },
                    enabled: r.enabled,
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
