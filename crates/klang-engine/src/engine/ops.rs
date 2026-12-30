//! Concrete state-mutating operations invoked by single RPCs and `history.batch`.

use std::collections::{BTreeMap, HashSet};

use klang_protocol::{
    AddEffectParams, AddRuleParams, AssignAppParams, CreateVirtualParams, Decibels,
    DspEffectParams, DspSlot, ImportAutoEqParams, LoadPresetParams, NodeId, Pan,
    RemoveEffectParams, ReorderEffectsParams, RoutingRule, RpcError, RpcErrorCode, RuleMatchField,
    SetBypassParams, SetGainParams, SetPanParams, SetSendParams, ToggleTargetParams,
    UpdateEffectParams, UpdateVirtualParams, VirtualNodeInfo,
};
use klang_pw::{NodeId as PwNodeId, VirtualNodeSpec};
use serde_json::Value;

use super::autoeq::parse_autoeq;
use super::convert::{
    apply_toggle, convert_virtual_kind, dsp_effect_from_table, map_cfg_err, map_pw_err,
    to_json_value, validate_dsp_effect, virtual_pw_name,
};
use super::{KlangEngine, MixerTarget};

/// Maximum accepted byte length of a user-supplied virtual-node label.
pub(super) const MAX_VIRTUAL_LABEL_BYTES: usize = 256;

pub(super) fn validate_virtual_label_length(label: &str) -> Result<(), RpcError> {
    if label.len() > MAX_VIRTUAL_LABEL_BYTES {
        return Err(RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("virtual node label exceeds maximum of {MAX_VIRTUAL_LABEL_BYTES} bytes"),
        ));
    }
    Ok(())
}

impl KlangEngine {
    pub(super) fn op_create_virtual(&mut self, p: CreateVirtualParams) -> Result<Value, RpcError> {
        if !klang_config::is_lowercase_slug(&p.id) {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!(
                    "virtual node id {:?} must be a non-empty lowercase slug ([a-z0-9_-]+)",
                    p.id
                ),
            ));
        }
        if p.label.trim().is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "virtual node label must not be empty",
            ));
        }
        validate_virtual_label_length(&p.label)?;
        if p.channels == 0 || p.channels > 8 {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("unsupported channel count {}; expected 1..=8", p.channels),
            ));
        }
        if self.state.virtual_nodes.iter().any(|n| n.id == p.id) {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("virtual node {:?} already exists", p.id),
            ));
        }
        for effect in &p.dsp {
            validate_dsp_effect(effect)?;
            self.check_dsp_effect_gain_ceiling(effect)?;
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
        let val = to_json_value(&info)?;
        self.state.virtual_nodes.push(info);
        Ok(val)
    }

    pub(super) fn op_update_virtual(&mut self, p: UpdateVirtualParams) -> Result<Value, RpcError> {
        if let Some(label) = &p.label {
            if label.trim().is_empty() {
                return Err(RpcError::new(
                    RpcErrorCode::INVALID_PARAMS,
                    "virtual node label must not be empty",
                ));
            }
            validate_virtual_label_length(label)?;
        }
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
        to_json_value(updated)
    }

    pub(super) fn op_delete_virtual(&mut self, id: &str) -> Result<Value, RpcError> {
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

    pub(super) fn op_assign_app(&mut self, p: &AssignAppParams) -> Result<Value, RpcError> {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let pw_target = self.resolve_target_pw_name(&p.target, &snap)?;
        let stream_info = snap.node(PwNodeId(p.app_node_id.0)).map(|s| {
            (
                s.name.clone(),
                s.target_object.clone(),
                s.binary.clone(),
                s.application_name.clone(),
            )
        });

        self.backend
            .set_stream_target_object(PwNodeId(p.app_node_id.0), Some(&pw_target))
            .map_err(map_pw_err)?;

        if let Some((stream_name, old_target, binary, app_name)) = stream_info {
            self.record_stream_touch(p.app_node_id, &stream_name, old_target, Some(pw_target));

            let remember = p.remember.unwrap_or(self.global.remember_app_routes);
            if remember {
                self.state.manual_stream_overrides.remove(&p.app_node_id);
                let (field, pattern) = if let Some(bin) = binary {
                    (RuleMatchField::Binary, bin)
                } else {
                    (RuleMatchField::AppName, app_name.unwrap_or(stream_name))
                };
                let rule = if let Some(pos) = self.state.rules.iter().position(|r| {
                    r.match_field == field && r.pattern.eq_ignore_ascii_case(&pattern)
                }) {
                    let mut existing = self.state.rules.remove(pos);
                    existing.target.clone_from(&p.target);
                    let cloned = existing.clone();
                    self.state.rules.insert(0, existing);
                    cloned
                } else {
                    let rule = RoutingRule {
                        id: self.alloc_rule_id(),
                        match_field: field,
                        pattern,
                        target: p.target.clone(),
                    };
                    self.state.rules.insert(0, rule.clone());
                    rule
                };
                self.clear_manual_overrides_matching(&rule);
                self.apply_routing_rules()?;
            } else {
                self.state
                    .manual_stream_overrides
                    .insert(p.app_node_id, stream_name);
            }
        }
        Ok(Value::Null)
    }

    pub(super) fn op_add_rule(&mut self, p: AddRuleParams) -> Result<Value, RpcError> {
        let rule = if let Some(pos) = self.state.rules.iter().position(|r| {
            r.match_field == p.match_field && r.pattern.eq_ignore_ascii_case(&p.pattern)
        }) {
            let mut existing = self.state.rules.remove(pos);
            existing.pattern = p.pattern;
            existing.target = p.target;
            let cloned = existing.clone();
            self.state.rules.insert(0, existing);
            cloned
        } else {
            let rule = RoutingRule {
                id: self.alloc_rule_id(),
                match_field: p.match_field,
                pattern: p.pattern,
                target: p.target,
            };
            self.state.rules.insert(0, rule.clone());
            rule
        };
        // Remove any other duplicate rule with the same (match_field, pattern) so first-match-wins
        // never shadows the updated target.
        self.state.rules.retain(|r| {
            r.id == rule.id
                || !(r.match_field == rule.match_field
                    && r.pattern.eq_ignore_ascii_case(&rule.pattern))
        });
        let val = to_json_value(&rule)?;
        self.clear_manual_overrides_matching(&rule);
        self.apply_routing_rules()?;
        Ok(val)
    }

    pub(super) fn op_remove_rule(&mut self, id: &str) -> Result<Value, RpcError> {
        let pos = self
            .state
            .rules
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| {
                RpcError::new(RpcErrorCode::NOT_FOUND, format!("rule {id:?} not found"))
            })?;
        self.state.rules.remove(pos);
        self.apply_routing_rules()?;
        Ok(Value::Null)
    }

    pub(super) fn op_add_patchbay_rule(
        &mut self,
        p: klang_protocol::AddPatchbayRuleParams,
    ) -> Result<Value, RpcError> {
        if p.output_node.trim().is_empty() || p.input_node.trim().is_empty() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "patchbay rule output_node and input_node must not be empty",
            ));
        }
        let id = self.alloc_rule_id();
        let rule = klang_protocol::PatchbayRule {
            id,
            output_node: p.output_node,
            output_port: p.output_port.filter(|s| !s.trim().is_empty()),
            input_node: p.input_node,
            input_port: p.input_port.filter(|s| !s.trim().is_empty()),
            action: p.action,
            enabled: p.enabled,
        };
        self.state.patchbay_rules.push(rule.clone());
        self.apply_patchbay_rules()?;
        serde_json::to_value(&rule).map_err(|err| {
            RpcError::new(
                RpcErrorCode::INTERNAL_ERROR,
                format!("failed to serialize patchbay rule: {err}"),
            )
        })
    }

    pub(super) fn op_remove_patchbay_rule(&mut self, id: &str) -> Result<Value, RpcError> {
        let pos = self
            .state
            .patchbay_rules
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("patchbay rule {id:?} not found"),
                )
            })?;
        let removed = self.state.patchbay_rules.remove(pos);
        if removed.enabled && removed.action == klang_protocol::PatchbayRuleAction::Connect {
            self.disconnect_links_for_removed_patchbay_rule(&removed);
        }
        Ok(Value::Null)
    }

    pub(super) fn op_set_gain(&mut self, p: &SetGainParams) -> Result<Value, RpcError> {
        self.check_gain_ceiling(p.gain_db)?;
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
                let pw_node = snap.node(PwNodeId(node_id.0)).ok_or_else(|| {
                    RpcError::new(RpcErrorCode::NOT_FOUND, format!("node {node_id} not found"))
                })?;
                let prev_gain = Decibels::new(pw_node.gain_db).unwrap_or(Decibels::ZERO);
                let current_muted = pw_node.muted;
                self.backend
                    .set_node_volume(PwNodeId(node_id.0), Some(p.gain_db.get()), None)
                    .map_err(map_pw_err)?;
                self.record_hw_touch(
                    node_id,
                    (prev_gain, current_muted),
                    (p.gain_db, current_muted),
                );
            }
        }
        Ok(Value::Null)
    }

    pub(super) fn op_set_pan(&mut self, p: &SetPanParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.pan = p.pan;
        Ok(Value::Null)
    }

    pub(super) fn op_set_mute(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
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
                let prev_muted = pw_node.muted;
                self.backend
                    .set_node_volume(PwNodeId(node_id.0), None, Some(next))
                    .map_err(map_pw_err)?;
                self.record_hw_touch(node_id, (current_gain, prev_muted), (current_gain, next));
            }
        }
        Ok(Value::Null)
    }

    pub(super) fn op_set_solo(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.solo = apply_toggle(node.solo, p.action);
        Ok(Value::Null)
    }

    pub(super) fn op_set_mono(&mut self, p: &ToggleTargetParams) -> Result<Value, RpcError> {
        let node = self.find_virtual_mut(&p.target)?;
        node.mono = apply_toggle(node.mono, p.action);
        Ok(Value::Null)
    }

    pub(super) fn op_set_send(&mut self, p: &SetSendParams) -> Result<Value, RpcError> {
        if let Some(gain) = p.gain_db {
            self.check_gain_ceiling(gain)?;
        }
        let node = self.find_virtual_mut(&p.source)?;
        let currently_on = node.sends.contains_key(&p.destination);
        let enable = apply_toggle(currently_on, p.action);
        if enable {
            let gain = p
                .gain_db
                .or_else(|| node.sends.get(&p.destination).copied())
                .unwrap_or(Decibels::ZERO);
            node.sends.insert(p.destination.clone(), gain);
        } else {
            node.sends.remove(&p.destination);
        }
        Ok(Value::Null)
    }

    pub(super) fn op_add_effect(&mut self, p: AddEffectParams) -> Result<Value, RpcError> {
        validate_dsp_effect(&p.effect)?;
        self.check_dsp_effect_gain_ceiling(&p.effect)?;
        let slot_id = self.alloc_slot_id();
        let slot = DspSlot {
            slot_id,
            bypassed: false,
            effect: p.effect,
        };
        let chain = self.dsp_chain_mut(&p.target)?;
        let idx = p.index.unwrap_or(chain.len()).min(chain.len());
        chain.insert(idx, slot.clone());
        to_json_value(&slot)
    }

    pub(super) fn op_update_effect(&mut self, p: UpdateEffectParams) -> Result<Value, RpcError> {
        validate_dsp_effect(&p.effect)?;
        self.check_dsp_effect_gain_ceiling(&p.effect)?;
        let chain = self.dsp_chain_mut(&p.target)?;
        let slot = chain
            .iter_mut()
            .find(|s| s.slot_id == p.slot_id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("dsp slot {:?} not found", p.slot_id),
                )
            })?;
        slot.effect = p.effect;
        to_json_value(slot)
    }

    pub(super) fn op_set_bypass(&mut self, p: &SetBypassParams) -> Result<Value, RpcError> {
        let chain = self.dsp_chain_mut(&p.target)?;
        if let Some(slot_id) = &p.slot_id {
            let slot = chain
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
            let any_active = chain.iter().any(|s| !s.bypassed);
            let next_bypassed = apply_toggle(!any_active, p.action);
            for slot in &mut *chain {
                slot.bypassed = next_bypassed;
            }
        }
        Ok(Value::Null)
    }

    pub(super) fn op_reorder_effects(
        &mut self,
        p: &ReorderEffectsParams,
    ) -> Result<Value, RpcError> {
        let chain = self.dsp_chain_mut(&p.target)?;
        if p.slot_ids.len() != chain.len() {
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
            if !chain.iter().any(|s| &s.slot_id == id) {
                return Err(RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("dsp slot {id:?} not found"),
                ));
            }
        }
        let mut reordered = Vec::with_capacity(chain.len());
        for id in &p.slot_ids {
            if let Some(pos) = chain.iter().position(|s| &s.slot_id == id) {
                reordered.push(chain.remove(pos));
            }
        }
        *chain = reordered;
        Ok(Value::Null)
    }

    pub(super) fn op_remove_effect(&mut self, p: &RemoveEffectParams) -> Result<Value, RpcError> {
        let chain = self.dsp_chain_mut(&p.target)?;
        let pos = chain
            .iter()
            .position(|s| s.slot_id == p.slot_id)
            .ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::NOT_FOUND,
                    format!("dsp slot {:?} not found", p.slot_id),
                )
            })?;
        chain.remove(pos);
        Ok(Value::Null)
    }

    /// Replaces the first matching effect slot on `target` (same variant discriminant), or appends
    /// a new slot if none exists.
    pub(super) fn op_upsert_effect(
        &mut self,
        target: &str,
        effect: DspEffectParams,
    ) -> Result<Value, RpcError> {
        validate_dsp_effect(&effect)?;
        self.check_dsp_effect_gain_ceiling(&effect)?;
        let target_disc = std::mem::discriminant(&effect);
        let existing_idx = self
            .dsp_chain(target)?
            .iter()
            .position(|s| std::mem::discriminant(&s.effect) == target_disc);

        if let Some(idx) = existing_idx {
            let chain = self.dsp_chain_mut(target)?;
            if let Some(slot) = chain.get_mut(idx) {
                slot.effect = effect;
                slot.bypassed = false;
                return to_json_value(slot);
            }
        }

        let slot_id = self.alloc_slot_id();
        let slot = DspSlot {
            slot_id,
            bypassed: false,
            effect,
        };
        let chain = self.dsp_chain_mut(target)?;
        chain.push(slot.clone());
        to_json_value(&slot)
    }

    pub(super) fn op_import_autoeq(&mut self, p: &ImportAutoEqParams) -> Result<Value, RpcError> {
        let eq = parse_autoeq(&p.contents)?;
        self.check_dsp_effect_gain_ceiling(&eq)?;
        self.op_upsert_effect(&p.target, eq)
    }

    pub(super) fn op_load_preset(&mut self, p: &LoadPresetParams) -> Result<Value, RpcError> {
        let preset = self
            .store
            .load_preset(&p.effect, &p.name)
            .map_err(map_cfg_err)?;
        let effect = dsp_effect_from_table(
            &preset.effect,
            &preset.params,
            &format!("preset {}/{}", p.effect, p.name),
        )?;
        self.op_upsert_effect(&p.target, effect)?;
        Ok(Value::Null)
    }
}
