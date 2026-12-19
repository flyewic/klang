//! Atomic mutations, `history.batch`, unified undo/redo, and topic diffing.

use std::mem;

use klang_protocol::{
    BatchParams, ClientSource, Decibels, DeleteVirtualParams, EventNotification, EventTopic, Pan,
    RemoveRuleParams, RpcError, RpcErrorCode, methods::method,
};
use serde_json::Value;

use super::convert::{make_event, map_cfg_err, parse_params, to_json_value};
use super::{KlangEngine, ReconcileErrorMode};
use crate::state::{EngineState, ProfileDiskOp, UndoRecord};

#[derive(Default)]
struct ExtraTopics {
    profile: bool,
    mixer: bool,
    route: bool,
}

impl KlangEngine {
    pub(super) fn mutate<F>(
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
        self.mutate_inner(source, label, coalesce_key, topic, None, op)
    }

    pub(super) fn mutate_with_history_before<F>(
        &mut self,
        source: ClientSource,
        label: String,
        topic: EventTopic,
        history_before: Option<EngineState>,
        op: F,
    ) -> Result<(Value, Vec<EventNotification>), RpcError>
    where
        F: FnOnce(&mut Self) -> Result<Value, RpcError>,
    {
        self.mutate_inner(source, label, None, topic, history_before, op)
    }

    fn mutate_inner<F>(
        &mut self,
        source: ClientSource,
        label: String,
        coalesce_key: Option<String>,
        topic: EventTopic,
        history_before: Option<EngineState>,
        op: F,
    ) -> Result<(Value, Vec<EventNotification>), RpcError>
    where
        F: FnOnce(&mut Self) -> Result<Value, RpcError>,
    {
        self.tx_log.clear();
        let mut before = self.snapshot_engine_state();
        let value = match op(self) {
            Ok(v) => v,
            Err(err) => {
                self.reconcile_rollback(&before);
                return Err(err);
            }
        };
        self.prune_device_chains();
        let mut after = self.capture_post_mutation_state();
        let history_before = if let Some(override_before) = history_before {
            self.history.prune_during_lease();
            self.tx_log.before_streams.clear();
            self.tx_log.before_hw.clear();
            override_before
        } else {
            before.stream_targets = mem::take(&mut self.tx_log.before_streams);
            before.hardware_volumes = mem::take(&mut self.tx_log.before_hw);
            before
        };
        after.stream_targets = mem::take(&mut self.tx_log.after_streams);
        after.hardware_volumes = mem::take(&mut self.tx_log.after_hw);

        let rev = self.bump_revision();
        let recorded_during_lease = self.lease_base_state.is_some();
        let entry = self.history.record(
            rev,
            source,
            label,
            history_before,
            after,
            coalesce_key,
            None,
            recorded_during_lease,
        );
        self.mark_profile_dirty();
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

    /// Applies an automatic state transition (e.g. a profile lease apply/restore) without
    /// recording it in user undo/redo history.
    pub(super) fn mutate_automatic<F>(
        &mut self,
        source: ClientSource,
        topic: EventTopic,
        op: F,
    ) -> Result<(Value, Vec<EventNotification>), RpcError>
    where
        F: FnOnce(&mut Self) -> Result<Value, RpcError>,
    {
        self.tx_log.clear();
        let before = self.snapshot_engine_state();
        let value = match op(self) {
            Ok(v) => v,
            Err(err) => {
                self.reconcile_rollback(&before);
                return Err(err);
            }
        };
        self.prune_device_chains();
        let rev = self.bump_revision();
        let events = vec![make_event(rev, topic, source, value.clone())];
        Ok((value, events))
    }

    pub(super) fn execute_batch(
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

        self.tx_log.clear();
        let mut before = self.snapshot_engine_state();
        for op in batch.operations {
            if let Err(err) = self.apply_batch_op(&op.method, op.params) {
                self.reconcile_rollback(&before);
                return Err(err);
            }
        }

        self.prune_device_chains();
        let mut after = self.capture_post_mutation_state();
        before.stream_targets = mem::take(&mut self.tx_log.before_streams);
        before.hardware_volumes = mem::take(&mut self.tx_log.before_hw);
        after.stream_targets = mem::take(&mut self.tx_log.after_streams);
        after.hardware_volumes = mem::take(&mut self.tx_log.after_hw);

        let affected_topics = diff_state_topics(&before, &after);
        let rev = self.bump_revision();
        let recorded_during_lease = self.lease_base_state.is_some();
        let entry = self.history.record(
            rev,
            source,
            batch.label,
            before,
            after,
            None,
            None,
            recorded_during_lease,
        );
        self.mark_profile_dirty();
        let val = to_json_value(&entry)?;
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
            method::ROUTE_PATCHBAY_ADD => self.op_add_patchbay_rule(parse_params(params)?),
            method::ROUTE_PATCHBAY_REMOVE => {
                let p: RemoveRuleParams = parse_params(params)?;
                self.op_remove_patchbay_rule(&p.id)
            }
            method::MIXER_SET_GAIN => self.op_set_gain(&parse_params(params)?),
            method::MIXER_SET_PAN => self.op_set_pan(&parse_params(params)?),
            method::MIXER_SET_MUTE => self.op_set_mute(&parse_params(params)?),
            method::MIXER_SET_SOLO => self.op_set_solo(&parse_params(params)?),
            method::MIXER_SET_MONO => self.op_set_mono(&parse_params(params)?),
            method::MIXER_SET_SEND => self.op_set_send(&parse_params(params)?),
            method::DSP_ADD_EFFECT => self.op_add_effect(parse_params(params)?),
            method::DSP_UPDATE_EFFECT => self.op_update_effect(parse_params(params)?),
            method::DSP_SET_BYPASS => self.op_set_bypass(&parse_params(params)?),
            method::DSP_REORDER => self.op_reorder_effects(&parse_params(params)?),
            method::DSP_REMOVE_EFFECT => self.op_remove_effect(&parse_params(params)?),
            method::DSP_IMPORT_AUTOEQ => self.op_import_autoeq(&parse_params(params)?),
            method::DSP_PRESETS_LOAD => self.op_load_preset(&parse_params(params)?),
            method::DSP_CHAINS_LOAD => self.op_load_chain_preset(&parse_params(params)?),
            method::DSP_AB_SWAP => {
                let p: klang_protocol::TargetNodeParams = parse_params(params)?;
                self.op_ab_swap(&p.target)
            }
            _ => Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                format!("method {method_name:?} is not supported inside history.batch"),
            )),
        }
    }

    pub(super) fn execute_undo(
        &mut self,
        source: ClientSource,
        count: usize,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        if self.lease_base_state.is_some() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "history.undo is disabled while a profile lease is active",
            ));
        }
        let before_all = self.state.clone();
        let mut undone_records: Vec<UndoRecord> = Vec::new();
        let mut extra = ExtraTopics::default();
        for _ in 0..count.max(1) {
            let Some(record) = self.history.pop_undo() else {
                break;
            };
            if let Some(ProfileDiskOp::Deleted { name, config }) = &record.disk_op {
                if let Err(err) = self.store.save_profile(name, config).map_err(map_cfg_err) {
                    self.history.push_undo(record);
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
                extra.profile = true;
            }
            extra.mixer |= !record.before.hardware_volumes.is_empty()
                || !record.after.hardware_volumes.is_empty();
            extra.route |=
                !record.before.stream_targets.is_empty() || !record.after.stream_targets.is_empty();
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
        self.mark_profile_dirty();
        self.finalize_history_events(source, &before_all, &extra, "undo", &undone)
    }

    pub(super) fn execute_redo(
        &mut self,
        source: ClientSource,
        count: usize,
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        if self.lease_base_state.is_some() {
            return Err(RpcError::new(
                RpcErrorCode::INVALID_PARAMS,
                "history.redo is disabled while a profile lease is active",
            ));
        }
        let before_all = self.state.clone();
        let mut redone_records: Vec<UndoRecord> = Vec::new();
        let mut extra = ExtraTopics::default();
        for _ in 0..count.max(1) {
            let Some(record) = self.history.pop_redo() else {
                break;
            };
            if let Some(ProfileDiskOp::Deleted { name, .. }) = &record.disk_op {
                if let Err(err) = self.store.delete_profile(name).map_err(map_cfg_err) {
                    self.history.push_redo(record);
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
                extra.profile = true;
            }
            extra.mixer |= !record.before.hardware_volumes.is_empty()
                || !record.after.hardware_volumes.is_empty();
            extra.route |=
                !record.before.stream_targets.is_empty() || !record.after.stream_targets.is_empty();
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
        self.mark_profile_dirty();
        self.finalize_history_events(source, &before_all, &extra, "redo", &redone)
    }

    fn finalize_history_events(
        &mut self,
        source: ClientSource,
        before_all: &EngineState,
        extra: &ExtraTopics,
        action_key: &str,
        entries: &[klang_protocol::HistoryEntry],
    ) -> Result<(Value, Vec<EventNotification>), RpcError> {
        let mut affected_topics = diff_state_topics(before_all, &self.state);
        if extra.profile && !affected_topics.contains(&EventTopic::Profile) {
            affected_topics.push(EventTopic::Profile);
        }
        if extra.mixer && !affected_topics.contains(&EventTopic::Mixer) {
            affected_topics.push(EventTopic::Mixer);
        }
        if extra.route && !affected_topics.contains(&EventTopic::Route) {
            affected_topics.push(EventTopic::Route);
        }
        let rev = self.bump_revision();
        let val = to_json_value(&entries)?;
        let mut events: Vec<EventNotification> = affected_topics
            .into_iter()
            .map(|topic| {
                make_event(
                    rev,
                    topic,
                    source,
                    serde_json::json!({ action_key: entries }),
                )
            })
            .collect();
        events.push(make_event(rev, EventTopic::History, source, val.clone()));
        Ok((val, events))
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
        .any(|b| !before.virtual_nodes.iter().any(|a| a.id == b.id) && !b.dsp_chain.is_empty())
        || before.device_chains != after.device_chains;
    if dsp_changed {
        topics.push(EventTopic::Dsp);
    }

    if before.rules != after.rules
        || before.patchbay_rules != after.patchbay_rules
        || before.stream_targets != after.stream_targets
    {
        topics.push(EventTopic::Route);
    }

    if before.active_profile != after.active_profile {
        topics.push(EventTopic::Profile);
    }

    topics
}
