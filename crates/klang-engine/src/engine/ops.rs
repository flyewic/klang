//! Concrete state-mutating operations invoked by single RPCs and `history.batch`.

use std::collections::{BTreeMap, HashSet};

use klang_protocol::{
    AddEffectParams, AddRuleParams, AssignAppParams, CreateVirtualParams, Decibels, DspSlot,
    NodeId, Pan, RemoveEffectParams, ReorderEffectsParams, RoutingRule, RpcError, RpcErrorCode,
    RuleMatchField, SetBypassParams, SetGainParams, SetPanParams, SetSendParams,
    ToggleTargetParams, UpdateEffectParams, UpdateVirtualParams, VirtualNodeInfo,
};
use klang_pw::{NodeId as PwNodeId, VirtualNodeSpec};
use serde_json::Value;

use super::convert::{apply_toggle, convert_virtual_kind, map_pw_err, virtual_pw_name};
use super::{KlangEngine, MixerTarget};

impl KlangEngine {
    pub(super) fn op_create_virtual(&mut self, p: CreateVirtualParams) -> Result<Value, RpcError> {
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

    pub(super) fn op_update_virtual(&mut self, p: UpdateVirtualParams) -> Result<Value, RpcError> {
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

    pub(super) fn op_add_rule(&mut self, p: AddRuleParams) -> Result<Value, RpcError> {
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
        Ok(Value::Null)
    }

    pub(super) fn op_set_gain(&mut self, p: &SetGainParams) -> Result<Value, RpcError> {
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

    pub(super) fn op_add_effect(&mut self, p: AddEffectParams) -> Result<Value, RpcError> {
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

    pub(super) fn op_update_effect(&mut self, p: UpdateEffectParams) -> Result<Value, RpcError> {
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

    pub(super) fn op_set_bypass(&mut self, p: &SetBypassParams) -> Result<Value, RpcError> {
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

    pub(super) fn op_reorder_effects(
        &mut self,
        p: &ReorderEffectsParams,
    ) -> Result<Value, RpcError> {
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

    pub(super) fn op_remove_effect(&mut self, p: &RemoveEffectParams) -> Result<Value, RpcError> {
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
}
