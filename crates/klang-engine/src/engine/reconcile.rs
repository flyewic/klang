//! PipeWire state reconciliation, target resolution, routing rules, and profile import/export.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;

use klang_config::{
    DeviceFxConfig, PatchbayRuleActionConfig, PatchbayRuleConfig, ProfileConfig, RoutingRuleConfig,
    RuleMatchFieldConfig, VirtualNodeConfig, VirtualNodeKindConfig,
};
use klang_protocol::{
    Decibels, DspEffectParams, NodeId, Pan, PatchbayRule, PatchbayRuleAction, RoutingRule,
    RpcError, RpcErrorCode, RuleMatchField, VirtualNodeInfo, VirtualNodeKind,
};
use klang_pw::{
    GraphIndex, GraphSnapshot, MatchRule, MediaClass, NodeId as PwNodeId,
    PortDirection as PwPortDirection, PortId as PwPortId, RuleField, VirtualNodeSpec,
    glob_matches_ignore_case, match_stream_to_target,
};
use tracing::warn;

use super::convert::{
    convert_virtual_kind, dsp_slot_from_config, dsp_slot_to_config, map_pw_err, virtual_pw_name,
};
use super::{GainCeilingPolicy, KlangEngine, MixerTarget, ReconcileErrorMode};
use crate::state::EngineState;

/// Result of clamping live engine state to a lowered gain ceiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct GainClampOutcome {
    pub(super) mixer_changed: bool,
    pub(super) dsp_changed: bool,
}

impl GainClampOutcome {
    pub(super) const fn any_changed(self) -> bool {
        self.mixer_changed || self.dsp_changed
    }
}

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
    /// Captures the current engine state for a history snapshot.
    pub(super) fn snapshot_engine_state(&self) -> EngineState {
        let graph = self.backend.snapshot().ok();
        self.build_snapshot_state(graph.as_ref(), false)
    }

    /// Captures live engine state including stream-target overrides and hardware volumes so
    /// temporary profile leases can restore the exact pre-lease routing state.
    pub(super) fn snapshot_live_state(&self) -> EngineState {
        let graph = self.backend.snapshot().ok();
        self.build_snapshot_state(graph.as_ref(), true)
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "snapshot builder selects whether live stream targets and hardware volumes are captured"
    )]
    fn build_snapshot_state(
        &self,
        graph: Option<&GraphSnapshot>,
        include_live_overrides: bool,
    ) -> EngineState {
        let mut snap_state = self.state.clone();
        snap_state.stream_targets.clear();
        snap_state.hardware_volumes.clear();
        if let Some(graph) = graph {
            snap_state.virtual_links = self.capture_virtual_links(graph);
            if include_live_overrides {
                for node in &graph.nodes {
                    if matches!(
                        node.media_class,
                        MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
                    ) {
                        snap_state.stream_targets.insert(
                            NodeId(node.id.0),
                            crate::state::StreamTargetRecord {
                                node_name: node.name.clone(),
                                target: node.target_object.clone(),
                            },
                        );
                    } else if !node.klang_managed
                        && matches!(
                            node.media_class,
                            MediaClass::AudioSink | MediaClass::AudioSource
                        )
                    {
                        let gain_db = Decibels::new(node.gain_db).unwrap_or(Decibels::ZERO);
                        snap_state
                            .hardware_volumes
                            .insert(NodeId(node.id.0), (gain_db, node.muted));
                    }
                }
            }
        }
        snap_state
    }

    /// Captures actual post-operation virtual links for history and undo/redo snapshots.
    pub(super) fn capture_post_mutation_state(&self) -> EngineState {
        let mut state = self.state.clone();
        if let Ok(graph) = self.backend.snapshot() {
            state.virtual_links = self.capture_virtual_links(&graph);
        }
        state
    }

    fn capture_virtual_links(&self, graph: &GraphSnapshot) -> Vec<(String, String)> {
        let index = graph.index();
        let managed_sends: HashSet<(PwNodeId, PwNodeId)> =
            self.managed_send_links.values().copied().collect();
        let trim_nodes: HashSet<PwNodeId> = self
            .managed_send_trims
            .values()
            .map(|trim| trim.node_id)
            .collect();
        let mut links = Vec::new();
        let mut seen = HashSet::new();
        for link in &graph.links {
            if managed_sends.contains(&(link.output_node, link.input_node))
                || trim_nodes.contains(&link.output_node)
                || trim_nodes.contains(&link.input_node)
            {
                continue;
            }
            if let (Some(out_node), Some(in_node)) =
                (index.node(link.output_node), index.node(link.input_node))
                && (out_node.klang_managed || in_node.klang_managed)
            {
                let pair = (out_node.name.clone(), in_node.name.clone());
                if seen.insert(pair.clone()) {
                    links.push(pair);
                }
            }
        }
        links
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

    pub(super) fn clear_manual_overrides_matching(&mut self, rule: &RoutingRule) {
        if self.state.manual_stream_overrides.is_empty() {
            return;
        }
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        let pw_rule = [MatchRule {
            field: match rule.match_field {
                RuleMatchField::Binary => RuleField::Binary,
                RuleMatchField::AppName => RuleField::AppName,
                RuleMatchField::MediaRole => RuleField::MediaRole,
            },
            pattern: rule.pattern.clone(),
            target: rule.target.clone(),
        }];
        self.state.manual_stream_overrides.retain(|id, name| {
            let Some(node) = snap.node(PwNodeId(id.0)) else {
                return false;
            };
            if node.name != *name {
                return false;
            }
            match_stream_to_target(node, &pw_rule).is_none()
        });
    }

    pub(super) fn apply_routing_rules(&mut self) -> Result<usize, RpcError> {
        if self.state.rules.is_empty() && self.state.manual_stream_overrides.is_empty() {
            return Ok(0);
        }
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        self.state.manual_stream_overrides.retain(|id, name| {
            snap.node(PwNodeId(id.0))
                .is_some_and(|node| node.name == *name)
        });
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

        let mut updates = Vec::new();
        for node in &snap.nodes {
            if !matches!(
                node.media_class,
                MediaClass::StreamOutputAudio | MediaClass::StreamInputAudio
            ) {
                continue;
            }
            if self
                .state
                .manual_stream_overrides
                .get(&NodeId(node.id.0))
                .is_some_and(|name| name == &node.name)
            {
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
        if block_rules.is_empty() && connect_rules.is_empty() {
            return Ok(0);
        }

        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let index = snap.index();
        let virtual_ids = self.patchbay_virtual_id_map();
        let mut applied = 0_usize;
        for rule in &block_rules {
            applied += self.apply_patchbay_block_rule(&snap, &index, &virtual_ids, rule);
        }
        if !connect_rules.is_empty() {
            let mut created_pairs: HashSet<(PwNodeId, PwPortId, PwNodeId, PwPortId)> =
                HashSet::new();
            for rule in &connect_rules {
                applied += self.apply_patchbay_connect_rule(
                    &index,
                    &virtual_ids,
                    rule,
                    &block_rules,
                    &mut created_pairs,
                );
            }
        }
        Ok(applied)
    }

    pub(super) fn patchbay_virtual_id_map(&self) -> HashMap<PwNodeId, String> {
        self.state
            .virtual_nodes
            .iter()
            .filter_map(|v| v.node_id.map(|id| (PwNodeId(id.0), v.id.clone())))
            .collect()
    }

    fn node_matches_patchbay(
        node: &klang_pw::PwNode,
        pattern: &str,
        virtual_ids: &HashMap<PwNodeId, String>,
    ) -> bool {
        if node.name.starts_with("klang.send.") {
            return false;
        }
        if glob_matches_ignore_case(pattern, &node.name) {
            return true;
        }
        // Also match Klang virtual node logical IDs (e.g. "music" -> "klang.sink.music").
        virtual_ids
            .get(&node.id)
            .is_some_and(|id| glob_matches_ignore_case(pattern, id))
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
    pub(super) fn is_node_pair_blocked_by_patchbay_indexed(
        &self,
        index: &GraphIndex<'_>,
        virtual_ids: &HashMap<PwNodeId, String>,
        src_id: PwNodeId,
        dest_id: PwNodeId,
    ) -> bool {
        let (Some(out_node), Some(in_node)) = (index.node(src_id), index.node(dest_id)) else {
            return false;
        };
        self.state.patchbay_rules.iter().any(|rule| {
            rule.enabled
                && rule.action == PatchbayRuleAction::Block
                && rule.output_port.is_none()
                && rule.input_port.is_none()
                && Self::node_matches_patchbay(out_node, &rule.output_node, virtual_ids)
                && Self::node_matches_patchbay(in_node, &rule.input_node, virtual_ids)
        })
    }

    /// Tears down existing PipeWire links matched by a removed `Connect` patchbay rule unless
    /// another remaining enabled `Connect` rule or managed send still requires them.
    pub(super) fn disconnect_links_for_removed_patchbay_rule(&mut self, removed: &PatchbayRule) {
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        let index = snap.index();
        let virtual_ids = self.patchbay_virtual_id_map();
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
                    (index.node(link.output_node), index.node(link.input_node))
                else {
                    return false;
                };
                let out_p = index.port(link.output_port);
                let in_p = index.port(link.input_port);
                let matches_rule = |rule: &PatchbayRule| {
                    Self::node_matches_patchbay(out_node, &rule.output_node, &virtual_ids)
                        && Self::node_matches_patchbay(in_node, &rule.input_node, &virtual_ids)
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
        index: &GraphIndex<'_>,
        virtual_ids: &HashMap<PwNodeId, String>,
        out_id: PwNodeId,
        out_port: PwPortId,
        in_id: PwNodeId,
        in_port: PwPortId,
        block_rules: &[&PatchbayRule],
    ) -> bool {
        let (Some(out_node), Some(in_node)) = (index.node(out_id), index.node(in_id)) else {
            return false;
        };
        let out_p = index.port(out_port);
        let in_p = index.port(in_port);
        block_rules.iter().any(|rule| {
            Self::node_matches_patchbay(out_node, &rule.output_node, virtual_ids)
                && Self::node_matches_patchbay(in_node, &rule.input_node, virtual_ids)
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
        index: &GraphIndex<'_>,
        virtual_ids: &HashMap<PwNodeId, String>,
        rule: &PatchbayRule,
        block_rules: &[&PatchbayRule],
        created_pairs: &mut HashSet<(PwNodeId, PwPortId, PwNodeId, PwPortId)>,
    ) -> usize {
        let nodes = index.nodes();
        let out_nodes: Vec<PwNodeId> = nodes
            .iter()
            .filter(|n| Self::node_matches_patchbay(n, &rule.output_node, virtual_ids))
            .map(|n| n.id)
            .collect();
        let in_nodes: Vec<PwNodeId> = nodes
            .iter()
            .filter(|n| Self::node_matches_patchbay(n, &rule.input_node, virtual_ids))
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
                        let out_ports: Vec<&klang_pw::PwPort> = index
                            .ports(out_id, PwPortDirection::Output)
                            .iter()
                            .copied()
                            .filter(|p| Self::port_matches_patchbay(p, rule.output_port.as_deref()))
                            .collect();
                        let in_ports: Vec<&klang_pw::PwPort> = index
                            .ports(in_id, PwPortDirection::Input)
                            .iter()
                            .copied()
                            .filter(|p| Self::port_matches_patchbay(p, rule.input_port.as_deref()))
                            .collect();
                        Self::match_filtered_ports(&out_ports, &in_ports)
                    } else {
                        index.match_port_pairs(out_id, in_id)
                    };

                let pairs: Vec<(PwPortId, PwPortId)> = candidate_pairs
                    .into_iter()
                    .filter(|&(op, ip)| {
                        !created_pairs.contains(&(out_id, op, in_id, ip))
                            && !index.has_link(out_id, op, in_id, ip)
                            && !Self::pair_blocked_by_rules(
                                index,
                                virtual_ids,
                                out_id,
                                op,
                                in_id,
                                ip,
                                block_rules,
                            )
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

    fn apply_patchbay_block_rule(
        &mut self,
        snap: &GraphSnapshot,
        index: &GraphIndex<'_>,
        virtual_ids: &HashMap<PwNodeId, String>,
        rule: &PatchbayRule,
    ) -> usize {
        let mut changes = 0_usize;
        for link in &snap.links {
            let (Some(out_node), Some(in_node)) =
                (index.node(link.output_node), index.node(link.input_node))
            else {
                continue;
            };
            if !Self::node_matches_patchbay(out_node, &rule.output_node, virtual_ids)
                || !Self::node_matches_patchbay(in_node, &rule.input_node, virtual_ids)
            {
                continue;
            }
            let out_port_ok = rule.output_port.is_none()
                || index
                    .port(link.output_port)
                    .is_some_and(|p| Self::port_matches_patchbay(p, rule.output_port.as_deref()));
            let in_port_ok = rule.input_port.is_none()
                || index
                    .port(link.input_port)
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
        let mut current = self.snapshot_engine_state();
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
        clamp_state_gains(&mut next, ceiling);
        let pre_snap = self.backend.snapshot().ok();
        let mut recreated_pw_names: HashSet<String> = HashSet::new();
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
                    node_name: pw_name.clone(),
                    description: vnode.label.clone(),
                    kind: convert_virtual_kind(vnode.kind),
                    channels: vnode.channels,
                });
                match (res, error_mode) {
                    (Ok(id), _) => {
                        recreated_pw_names.insert(pw_name);
                        Some(NodeId(id.0))
                    }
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

        next.stream_targets.clear();
        next.hardware_volumes.clear();
        self.state = next;
        self.restore_links_and_overrides(from, to, ceiling, &recreated_pw_names);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "reconciles virtual link diffs, removed patchbay rules, stream targets, and hardware volumes"
    )]
    fn restore_links_and_overrides(
        &mut self,
        from: &EngineState,
        to: &EngineState,
        ceiling: f32,
        recreated_pw_names: &HashSet<String>,
    ) {
        let patchbay_changed = from.patchbay_rules != to.patchbay_rules;
        // Tear down links created by `Connect` rules that disappeared or changed in the
        // destination state before restoring `to.virtual_links`, so pre-existing manual links
        // in `to.virtual_links` that matched a removed rule are recreated below.
        let removed_connects: Vec<PatchbayRule> = if patchbay_changed {
            let dest_connects: Vec<&PatchbayRule> = to
                .patchbay_rules
                .iter()
                .filter(|r| r.enabled && r.action == PatchbayRuleAction::Connect)
                .collect();
            let removed: Vec<PatchbayRule> = from
                .patchbay_rules
                .iter()
                .filter(|r| r.enabled && r.action == PatchbayRuleAction::Connect)
                .filter(|r| !dest_connects.contains(r))
                .cloned()
                .collect();
            for rule in &removed {
                self.disconnect_links_for_removed_patchbay_rule(rule);
            }
            removed
        } else {
            Vec::new()
        };

        let links_changed = from.virtual_links != to.virtual_links
            || !recreated_pw_names.is_empty()
            || !removed_connects.is_empty();
        let overrides_changed = !from.stream_targets.is_empty()
            || !to.stream_targets.is_empty()
            || !from.hardware_volumes.is_empty()
            || !to.hardware_volumes.is_empty();
        let post_snap = if links_changed || overrides_changed || patchbay_changed {
            self.backend.snapshot().ok()
        } else {
            None
        };

        if let Some(snap) = &post_snap
            && links_changed
        {
            let index = snap.index();
            let from_links: HashSet<(&str, &str)> = from
                .virtual_links
                .iter()
                .map(|(out, input)| (out.as_str(), input.as_str()))
                .collect();
            let to_links: HashSet<(&str, &str)> = to
                .virtual_links
                .iter()
                .map(|(out, input)| (out.as_str(), input.as_str()))
                .collect();
            let virtual_ids = self.patchbay_virtual_id_map();
            let matches_connect_rules = |rules: &[PatchbayRule],
                                         out_name: &str,
                                         in_name: &str|
             -> bool {
                let (Some(out_node), Some(in_node)) =
                    (index.node_by_name(out_name), index.node_by_name(in_name))
                else {
                    return false;
                };
                rules.iter().any(|rule| {
                    rule.enabled
                        && rule.action == PatchbayRuleAction::Connect
                        && Self::node_matches_patchbay(out_node, &rule.output_node, &virtual_ids)
                        && Self::node_matches_patchbay(in_node, &rule.input_node, &virtual_ids)
                })
            };
            for (out_name, in_name) in &from.virtual_links {
                if to_links.contains(&(out_name.as_str(), in_name.as_str()))
                    || matches_connect_rules(&from.patchbay_rules, out_name, in_name)
                    || matches_connect_rules(&to.patchbay_rules, out_name, in_name)
                {
                    continue;
                }
                let managed_send = self.managed_send_links.values().any(|&(src, dst)| {
                    index
                        .node(src)
                        .is_some_and(|n| n.name.as_str() == out_name.as_str())
                        && index
                            .node(dst)
                            .is_some_and(|n| n.name.as_str() == in_name.as_str())
                });
                if managed_send {
                    continue;
                }
                if let (Some(out_node), Some(in_node)) =
                    (index.node_by_name(out_name), index.node_by_name(in_name))
                    && let Err(err) = self.backend.unlink_nodes(out_node.id, in_node.id)
                {
                    warn!(out_name, in_name, error = %err, "failed to remove virtual link");
                }
            }
            for (out_name, in_name) in &to.virtual_links {
                let endpoint_recreated =
                    recreated_pw_names.contains(out_name) || recreated_pw_names.contains(in_name);
                let disconnected_by_removed_rule =
                    matches_connect_rules(&removed_connects, out_name, in_name);
                let keep_existing = !endpoint_recreated
                    && !disconnected_by_removed_rule
                    && from_links.contains(&(out_name.as_str(), in_name.as_str()));
                if keep_existing || matches_connect_rules(&to.patchbay_rules, out_name, in_name) {
                    continue;
                }
                if let (Some(out_node), Some(in_node)) =
                    (index.node_by_name(out_name), index.node_by_name(in_name))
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
            if let Some(snap) = &post_snap {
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

        if patchbay_changed && let Err(err) = self.apply_patchbay_rules() {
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
            manual_stream_overrides: BTreeMap::new(),
        };
        for device in &profile.device_fx {
            let mut chain = Vec::with_capacity(device.dsp_chain.len());
            for slot_cfg in &device.dsp_chain {
                let mut slot = dsp_slot_from_config(slot_cfg)?;
                self.enforce_dsp_effect_gain_policy(&mut slot.effect, ceiling_policy)?;
                chain.push(slot);
            }
            desired
                .device_chains
                .insert(device.node_name.clone(), chain);
        }

        for v in &profile.virtual_nodes {
            super::ops::validate_virtual_label_length(&v.label)?;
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
                let mut slot = dsp_slot_from_config(slot_cfg)?;
                self.enforce_dsp_effect_gain_policy(&mut slot.effect, ceiling_policy)?;
                dsp_chain.push(slot);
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

    /// Clamps all existing virtual-node gains/sends, DSP preamps, stored A/B preamps, and live
    /// hardware device volumes to the current safety ceiling.
    #[expect(
        clippy::too_many_lines,
        reason = "clamps virtual nodes, sends, DSP preamps, A/B chains, device chains, and hardware volumes"
    )]
    pub(super) fn clamp_state_to_gain_ceiling(&mut self) -> GainClampOutcome {
        let ceiling = self.gain_ceiling();
        let ceiling_db = Decibels::new(ceiling).unwrap_or(Decibels::ZERO);
        let mut outcome = GainClampOutcome::default();
        let mut clamped_virtual_nodes = Vec::new();
        for vnode in &mut self.state.virtual_nodes {
            if vnode.gain_db > ceiling_db {
                vnode.gain_db = ceiling_db;
                outcome.mixer_changed = true;
                if let Some(node_id) = vnode.node_id {
                    clamped_virtual_nodes.push((node_id, ceiling_db));
                }
            }
            for gain in vnode.sends.values_mut() {
                if *gain > ceiling_db {
                    *gain = ceiling_db;
                    outcome.mixer_changed = true;
                }
            }
            for slot in &mut vnode.dsp_chain {
                if let DspEffectParams::ParametricEq { preamp_db, .. } = &mut slot.effect
                    && *preamp_db > ceiling_db
                {
                    *preamp_db = ceiling_db;
                    outcome.dsp_changed = true;
                }
            }
        }
        for chain in self.state.device_chains.values_mut() {
            for slot in chain {
                if let DspEffectParams::ParametricEq { preamp_db, .. } = &mut slot.effect
                    && *preamp_db > ceiling_db
                {
                    *preamp_db = ceiling_db;
                    outcome.dsp_changed = true;
                }
            }
        }
        for chain in self.state.ab_chains.values_mut() {
            for slot in chain {
                if let DspEffectParams::ParametricEq { preamp_db, .. } = &mut slot.effect
                    && *preamp_db > ceiling_db
                {
                    *preamp_db = ceiling_db;
                    outcome.dsp_changed = true;
                }
            }
        }
        let mut devices_changed = false;
        let ceiling_f64 = f64::from(ceiling);
        for binding in self.devices.devices.values_mut() {
            for slot in &mut binding.dsp_chain {
                if slot.effect != "parametric_eq" {
                    continue;
                }
                if let Some(val) = slot.params.get_mut("preamp_db") {
                    let exceeds = match val {
                        toml::Value::Float(v) => *v > ceiling_f64,
                        toml::Value::Integer(v) => {
                            i32::try_from(*v).map_or(*v > 0, |i| f64::from(i) > ceiling_f64)
                        }
                        toml::Value::String(_)
                        | toml::Value::Boolean(_)
                        | toml::Value::Datetime(_)
                        | toml::Value::Array(_)
                        | toml::Value::Table(_) => false,
                    };
                    if exceeds {
                        *val = toml::Value::Float(ceiling_f64);
                        devices_changed = true;
                        outcome.dsp_changed = true;
                    }
                }
            }
        }
        if devices_changed && let Err(err) = self.store.save_devices(&self.devices) {
            warn!(error = %err, "failed to persist clamped device DSP chains");
        }
        for (node_id, gain_db) in clamped_virtual_nodes {
            if let Err(err) =
                self.backend
                    .set_node_volume(PwNodeId(node_id.0), Some(gain_db.get()), None)
            {
                warn!(
                    node_id = node_id.0,
                    error = %err,
                    "failed to apply gain ceiling to virtual node"
                );
            }
        }
        if let Ok(snap) = self.backend.snapshot() {
            for node in &snap.nodes {
                if node.klang_managed
                    || !matches!(
                        node.media_class,
                        MediaClass::AudioSink | MediaClass::AudioSource
                    )
                    || node.gain_db <= ceiling
                {
                    continue;
                }
                if let Err(err) =
                    self.backend
                        .set_node_volume(PwNodeId(node.id.0), Some(ceiling), None)
                {
                    warn!(
                        node_id = node.id.0,
                        error = %err,
                        "failed to apply gain ceiling to hardware node"
                    );
                } else {
                    outcome.mixer_changed = true;
                }
            }
        }
        outcome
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
        profile_config_from_state(&self.state)
    }
}

/// Converts live engine state into a persistable [`ProfileConfig`].
pub(super) fn profile_config_from_state(state: &EngineState) -> Result<ProfileConfig, RpcError> {
    let mut virtual_nodes = Vec::with_capacity(state.virtual_nodes.len());
    for v in &state.virtual_nodes {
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
    let mut device_fx = Vec::with_capacity(state.device_chains.len());
    for (node_name, chain) in &state.device_chains {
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
        rules: state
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
        patchbay_rules: state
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

fn clamp_state_gains(state: &mut EngineState, ceiling: f32) {
    let ceiling_db = Decibels::new(ceiling).unwrap_or(Decibels::ZERO);
    for vnode in &mut state.virtual_nodes {
        if vnode.gain_db > ceiling_db {
            vnode.gain_db = ceiling_db;
        }
        for gain in vnode.sends.values_mut() {
            if *gain > ceiling_db {
                *gain = ceiling_db;
            }
        }
        clamp_chain_preamps(&mut vnode.dsp_chain, ceiling_db);
    }
    for chain in state.device_chains.values_mut() {
        clamp_chain_preamps(chain, ceiling_db);
    }
    for chain in state.ab_chains.values_mut() {
        clamp_chain_preamps(chain, ceiling_db);
    }
}

fn clamp_chain_preamps(chain: &mut [klang_protocol::DspSlot], ceiling_db: Decibels) {
    for slot in chain {
        if let DspEffectParams::ParametricEq { preamp_db, .. } = &mut slot.effect
            && *preamp_db > ceiling_db
        {
            *preamp_db = ceiling_db;
        }
    }
}
