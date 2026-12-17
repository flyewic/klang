//! Hardware device bindings (`devices.*` RPCs), alias + fallback resolution, and send linking.

use std::collections::{BTreeMap, HashSet};

use klang_config::{DeviceBindingConfig, VirtualNodeKindConfig, validate_slug};
use klang_protocol::{
    ClientSource, Decibels, DeviceBindingInfo, DspEffectParams, DspSlot, EventNotification,
    EventTopic, NodeId, RemoveDeviceBindingParams, RpcError, RpcErrorCode, SetDeviceBindingParams,
    VirtualNodeKind, methods::method,
};
use klang_pw::{GraphSnapshot, MediaClass, NodeId as PwNodeId, PwNode, glob_matches_ignore_case};
use serde_json::Value;
use tracing::warn;

use super::KlangEngine;
use super::convert::{
    dsp_slot_from_config, dsp_slot_to_config, make_event, map_cfg_err, map_pw_err, parse_params,
    to_ok, validate_dsp_effect,
};

type RpcResult = Result<(Value, Vec<EventNotification>), RpcError>;

/// Resolved live PipeWire hardware node for a logical device alias.
#[derive(Debug, Clone)]
pub(super) struct ResolvedDevice {
    pub(super) node_id: NodeId,
    pub(super) node_name: String,
    pub(super) media_class: MediaClass,
    pub(super) using_fallback: bool,
}

impl KlangEngine {
    pub(super) fn dispatch_devices(
        &mut self,
        source: ClientSource,
        method_name: &str,
        params: Value,
    ) -> RpcResult {
        match method_name {
            method::DEVICES_LIST => self.handle_devices_list(),
            method::DEVICES_SET => {
                let p: SetDeviceBindingParams = parse_params(params)?;
                self.handle_devices_set(source, p)
            }
            method::DEVICES_REMOVE => {
                let p: RemoveDeviceBindingParams = parse_params(params)?;
                self.handle_devices_remove(source, &p)
            }
            method::DEVICES_PROFILES_LIST => self.handle_devices_profiles_list(),
            method::DEVICES_PROFILES_SET => {
                let p: klang_protocol::SetDeviceProfileParams = parse_params(params)?;
                self.handle_devices_profiles_set(source, &p)
            }
            _ => Err(RpcError::new(
                RpcErrorCode::METHOD_NOT_FOUND,
                format!("unknown method {method_name:?}"),
            )),
        }
    }

    fn handle_devices_profiles_list(&self) -> RpcResult {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let list: Vec<klang_protocol::AudioDeviceProfilesInfo> = snap
            .devices
            .iter()
            .map(|dev| klang_protocol::AudioDeviceProfilesInfo {
                device_id: NodeId(dev.id.0),
                name: dev.name.clone(),
                description: dev.description.clone(),
                active_profile_index: dev.active_profile_index,
                profiles: dev
                    .profiles
                    .iter()
                    .map(|p| klang_protocol::CardProfileInfo {
                        index: p.index,
                        name: p.name.clone(),
                        description: p.description.clone(),
                        available: p.available,
                    })
                    .collect(),
            })
            .collect();
        to_ok(&list, Vec::new())
    }

    fn handle_devices_profiles_set(
        &mut self,
        source: ClientSource,
        p: &klang_protocol::SetDeviceProfileParams,
    ) -> RpcResult {
        self.backend
            .set_device_profile(klang_pw::NodeId(p.device_id.0), p.profile_index)
            .map_err(map_pw_err)?;
        let rev = self.bump_revision();
        let evt = make_event(
            rev,
            EventTopic::Graph,
            source,
            serde_json::json!({
                "device_profile": {
                    "device_id": p.device_id,
                    "profile_index": p.profile_index,
                }
            }),
        );
        to_ok(&Value::Null, vec![evt])
    }

    fn handle_devices_list(&self) -> RpcResult {
        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let list: Vec<DeviceBindingInfo> = self
            .devices
            .devices
            .iter()
            .map(|(alias, binding)| self.build_device_binding_info(alias, binding, &snap))
            .collect();
        to_ok(&list, Vec::new())
    }

    fn handle_devices_set(&mut self, source: ClientSource, p: SetDeviceBindingParams) -> RpcResult {
        validate_slug("device", &p.alias).map_err(map_cfg_err)?;
        let cfg_slots = match p.dsp_chain {
            Some(slots) => {
                let mut converted = Vec::with_capacity(slots.len());
                for slot in &slots {
                    validate_dsp_effect(&slot.effect)?;
                    if let DspEffectParams::ParametricEq { preamp_db, .. } = &slot.effect {
                        self.check_gain_ceiling(*preamp_db)?;
                    }
                    converted.push(dsp_slot_to_config(slot)?);
                }
                converted
            }
            None => self
                .devices
                .devices
                .get(&p.alias)
                .map_or_default(|existing| existing.dsp_chain.clone()),
        };

        let binding = DeviceBindingConfig {
            kind: p.kind.map(device_kind_to_config),
            node_name: p.node_name,
            device_serial: p.device_serial,
            bluetooth_address: p.bluetooth_address,
            description: p.description,
            fallback: p.fallback,
            dsp_chain: cfg_slots,
        };
        binding.validate(&p.alias).map_err(map_cfg_err)?;

        let mut next = self.devices.clone();
        next.devices.insert(p.alias.clone(), binding);
        self.store.save_devices(&next).map_err(map_cfg_err)?;
        self.devices = next;
        drop(self.apply_routing_rules());

        let snap = self.backend.snapshot().map_err(map_pw_err)?;
        let info = self.devices.devices.get(&p.alias).map_or_else(
            || DeviceBindingInfo {
                alias: p.alias.clone(),
                kind: None,
                node_name: None,
                device_serial: None,
                bluetooth_address: None,
                description: None,
                fallback: Vec::new(),
                dsp_chain: Vec::new(),
                matched_node_id: None,
                matched_node_name: None,
                resolved_node_id: None,
                resolved_node_name: None,
                using_fallback: false,
            },
            |b| self.build_device_binding_info(&p.alias, b, &snap),
        );
        let rev = self.bump_revision();
        let evt = make_event(
            rev,
            EventTopic::Graph,
            source,
            serde_json::json!({ "device_binding_set": p.alias }),
        );
        to_ok(&info, vec![evt])
    }

    fn handle_devices_remove(
        &mut self,
        source: ClientSource,
        p: &RemoveDeviceBindingParams,
    ) -> RpcResult {
        validate_slug("device", &p.alias).map_err(map_cfg_err)?;
        if !self.devices.devices.contains_key(&p.alias) {
            return Err(RpcError::new(
                RpcErrorCode::NOT_FOUND,
                format!("device binding {:?} not found", p.alias),
            ));
        }
        let mut next = self.devices.clone();
        next.devices.remove(&p.alias);
        self.store.save_devices(&next).map_err(map_cfg_err)?;
        self.devices = next;
        drop(self.apply_routing_rules());

        let rev = self.bump_revision();
        let evt = make_event(
            rev,
            EventTopic::Graph,
            source,
            serde_json::json!({ "device_binding_removed": p.alias }),
        );
        Ok((Value::Null, vec![evt]))
    }

    fn build_device_binding_info(
        &self,
        alias: &str,
        binding: &DeviceBindingConfig,
        snap: &GraphSnapshot,
    ) -> DeviceBindingInfo {
        let direct = match_device_binding(binding, snap);
        let resolved = self.resolve_device_alias(alias, snap);
        let dsp_chain: Vec<DspSlot> = binding
            .dsp_chain
            .iter()
            .filter_map(|slot| dsp_slot_from_config(slot).ok())
            .collect();
        DeviceBindingInfo {
            alias: alias.to_owned(),
            kind: binding.kind.map(device_kind_from_config),
            node_name: binding.node_name.clone(),
            device_serial: binding.device_serial.clone(),
            bluetooth_address: binding.bluetooth_address.clone(),
            description: binding.description.clone(),
            fallback: binding.fallback.clone(),
            dsp_chain,
            matched_node_id: direct.map(|n| NodeId(n.id.0)),
            matched_node_name: direct.map(|n| n.name.clone()),
            resolved_node_id: resolved.as_ref().map(|r| r.node_id),
            resolved_node_name: resolved.as_ref().map(|r| r.node_name.clone()),
            using_fallback: resolved.as_ref().is_some_and(|r| r.using_fallback),
        }
    }

    /// Resolves a logical device alias (`[devices.<alias>]`) against `snap`, walking ordered
    /// `fallback` entries (cycle-safe) when the primary device is disconnected.
    pub(super) fn resolve_device_alias(
        &self,
        alias: &str,
        snap: &GraphSnapshot,
    ) -> Option<ResolvedDevice> {
        let mut visited = HashSet::new();
        self.resolve_device_alias_inner(alias, snap, &mut visited, false)
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "internal recursion flag tracking whether we traversed a fallback edge"
    )]
    fn resolve_device_alias_inner<'a>(
        &'a self,
        alias: &'a str,
        snap: &GraphSnapshot,
        visited: &mut HashSet<&'a str>,
        using_fallback: bool,
    ) -> Option<ResolvedDevice> {
        if !visited.insert(alias) {
            return None;
        }
        let binding = self.devices.devices.get(alias)?;
        if let Some(node) = match_device_binding(binding, snap) {
            return Some(ResolvedDevice {
                node_id: NodeId(node.id.0),
                node_name: node.name.clone(),
                media_class: node.media_class,
                using_fallback,
            });
        }
        for fb in &binding.fallback {
            if let Some(resolved) = self.resolve_device_alias_inner(fb, snap, visited, true) {
                return Some(resolved);
            }
            if let Some(node) = snap.node_by_name(fb)
                && is_hardware_device(node.media_class)
            {
                return Some(ResolvedDevice {
                    node_id: NodeId(node.id.0),
                    node_name: node.name.clone(),
                    media_class: node.media_class,
                    using_fallback: true,
                });
            }
        }
        None
    }

    /// Returns `node.name`s of currently connected hardware devices that have a non-empty
    /// fallback DSP chain configured in `devices.toml`.
    pub(super) fn devices_toml_chain_names(&self, snap: &GraphSnapshot) -> HashSet<String> {
        let mut names = HashSet::new();
        for binding in self.devices.devices.values() {
            if binding.dsp_chain.is_empty() {
                continue;
            }
            if let Some(node) = match_device_binding(binding, snap) {
                names.insert(node.name.clone());
            }
        }
        names
    }

    /// Computes effective per-device DSP chains by merging profile-level `[[device_fx]]` (higher
    /// precedence, including explicit empty overrides) with `[devices.<alias>]` chains matched
    /// against currently connected hardware.
    pub(super) fn effective_device_chains(
        &self,
        snap: &GraphSnapshot,
    ) -> BTreeMap<String, Vec<DspSlot>> {
        let mut effective = self.state.device_chains.clone();
        for binding in self.devices.devices.values() {
            if binding.dsp_chain.is_empty() {
                continue;
            }
            let Some(node) = match_device_binding(binding, snap) else {
                continue;
            };
            if effective.contains_key(&node.name) {
                continue;
            }
            let slots: Vec<DspSlot> = binding
                .dsp_chain
                .iter()
                .filter_map(|slot| dsp_slot_from_config(slot).ok())
                .collect();
            if !slots.is_empty() {
                effective.insert(node.name.clone(), slots);
            }
        }
        effective.retain(|_, chain| !chain.is_empty());
        let ceiling = self.gain_ceiling();
        let ceiling_db = Decibels::new(ceiling).unwrap_or(Decibels::ZERO);
        for chain in effective.values_mut() {
            for slot in chain {
                if let DspEffectParams::ParametricEq { preamp_db, .. } = &mut slot.effect
                    && *preamp_db > ceiling_db
                {
                    *preamp_db = ceiling_db;
                }
            }
        }
        effective
    }

    /// Reconciles PipeWire links and per-send trim nodes for all virtual-node `sends`
    /// (resolving logical device aliases, fallbacks, virtual nodes, and hardware `node.name`s).
    ///
    /// Unity (`0.0 dB`) sends link directly (`src -> dest`); non-unity sends insert a lightweight
    /// hidden trim node (`klang.send.<src>.<dest>`) applying smoothed RT `gain_db` in-place.
    pub(super) fn sync_virtual_sends(&mut self) {
        if !self.sync_virtual_sends_needed() {
            return;
        }
        let Ok(snap) = self.backend.snapshot() else {
            return;
        };
        self.sync_virtual_sends_with_snapshot(&snap);
    }

    fn sync_virtual_sends_needed(&self) -> bool {
        self.state.virtual_nodes.iter().any(|v| !v.sends.is_empty())
            || !self.managed_send_links.is_empty()
            || !self.managed_send_trims.is_empty()
            || !self.failed_send_trims.is_empty()
    }

    /// Snapshot-backed send reconciliation used by shared reconcile/DSP passes.
    #[expect(
        clippy::too_many_lines,
        reason = "reconciles direct links and hidden trim nodes for all virtual sends"
    )]
    pub(super) fn sync_virtual_sends_with_snapshot(&mut self, snap: &GraphSnapshot) {
        if !self.sync_virtual_sends_needed() {
            return;
        }
        self.refresh_dsp_frame_config_from(snap);
        let index = snap.index();

        let mut desired: BTreeMap<(String, String), (PwNodeId, PwNodeId, f32, u16)> =
            BTreeMap::new();
        let gain_ceiling = self.gain_ceiling();
        let virtual_ids = self.patchbay_virtual_id_map();
        for v in &self.state.virtual_nodes {
            let Some(src_id) = v.node_id else {
                continue;
            };
            let src_pw_id = PwNodeId(src_id.0);
            for (dest, gain) in &v.sends {
                if let Some((pw_name, _)) = self.resolve_target_pw_info_opt(dest, snap)
                    && let Some(dest_node) = index.node_by_name(&pw_name)
                    && dest_node.id != src_pw_id
                    && !self.is_node_pair_blocked_by_patchbay_indexed(
                        &index,
                        &virtual_ids,
                        src_pw_id,
                        dest_node.id,
                    )
                {
                    desired.insert(
                        (v.id.clone(), dest.clone()),
                        (
                            src_pw_id,
                            dest_node.id,
                            gain.get().min(gain_ceiling),
                            v.channels,
                        ),
                    );
                }
            }
        }

        // Remove trim nodes for sends that were removed, changed endpoints, lost their PipeWire
        // node, or returned to unity.
        let stale_trims: Vec<(String, String)> = self
            .managed_send_trims
            .iter()
            .filter_map(|(key, trim)| {
                let keep = snap.node(trim.node_id).is_some()
                    && desired.get(key).is_some_and(|&(src, dest, gain_db, _)| {
                        src == trim.src_id && dest == trim.dest_id && gain_db.abs() > 1e-4
                    });
                (!keep).then(|| key.clone())
            })
            .collect();
        for key in stale_trims {
            if let Some(trim) = self.managed_send_trims.remove(&key) {
                drop(self.backend.destroy_virtual_node(trim.node_id));
            }
        }

        // Unlink direct sends that were removed, changed destination, or promoted to a trim node.
        let stale_direct: Vec<((String, String), PwNodeId, PwNodeId)> = self
            .managed_send_links
            .iter()
            .filter_map(|(key, &(old_src, old_dest))| {
                let keep = desired.get(key).is_some_and(|&(new_src, new_dest, db, _)| {
                    new_src == old_src && new_dest == old_dest && db.abs() <= 1e-4
                });
                (!keep).then(|| (key.clone(), old_src, old_dest))
            })
            .collect();
        for (key, old_src, old_dest) in stale_direct {
            self.managed_send_links.remove(&key);
            let still_wanted_direct = desired
                .values()
                .any(|&(s, d, db, _)| s == old_src && d == old_dest && db.abs() <= 1e-4);
            if !still_wanted_direct && snap.node(old_src).is_some() && snap.node(old_dest).is_some()
            {
                drop(self.backend.unlink_nodes(old_src, old_dest));
            }
        }

        let (sample_rate_hz, max_block_size) = self.dsp_frame_config();

        // Reconcile every desired send (trim node for non-unity gain, direct link for unity).
        for (key, (src_id, dest_id, gain_db, channels)) in desired {
            if gain_db.abs() > 1e-4 {
                if let Some(trim) = self.managed_send_trims.get_mut(&key) {
                    trim.controller.drain_trash();
                    if (trim.last_sample_rate_hz - sample_rate_hz).abs() > 1e-3
                        && trim
                            .controller
                            .send(klang_dsp::DspCommand::SetSampleRate(sample_rate_hz))
                    {
                        trim.last_sample_rate_hz = sample_rate_hz;
                    }
                    if (trim.last_gain_db - gain_db).abs() > 1e-6
                        && trim
                            .controller
                            .send(klang_dsp::DspCommand::SetGainDb(gain_db))
                    {
                        trim.last_gain_db = gain_db;
                    }
                    let trim_id = trim.node_id;
                    if !snap
                        .links
                        .iter()
                        .any(|l| l.output_node == src_id && l.input_node == trim_id)
                    {
                        drop(self.backend.link_nodes(src_id, trim_id));
                    }
                    if !snap
                        .links
                        .iter()
                        .any(|l| l.output_node == trim_id && l.input_node == dest_id)
                    {
                        drop(self.backend.link_nodes(trim_id, dest_id));
                    }
                    continue;
                }
                if self.failed_send_trims.contains(&key) {
                    continue;
                }
                let dest_slug: String = key
                    .1
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let mut hash: u32 = 0x811c_9dc5;
                for &b in key.1.as_bytes() {
                    hash ^= u32::from(b);
                    hash = hash.wrapping_mul(0x0100_0193);
                }
                let trim_name = format!("klang.send.{}.{dest_slug}_{hash:08x}", key.0);
                let spec = klang_pw::VirtualNodeSpec {
                    node_name: trim_name,
                    description: format!("Send {} -> {}", key.0, key.1),
                    kind: klang_pw::VirtualNodeKind::Sink,
                    channels,
                };
                match self.backend.create_filter_node(&spec) {
                    Ok(trim_id) => {
                        let (proc, ctrl, _tap) = klang_dsp::dsp_node_channel(
                            sample_rate_hz,
                            max_block_size,
                            klang_dsp::InitialNodeGain {
                                gain_db,
                                muted: false,
                            },
                        );
                        if self
                            .backend
                            .attach_audio_processor(
                                trim_id,
                                Some(Box::new(super::dsp_runtime::PwDspAdapter::new(
                                    proc,
                                    max_block_size,
                                ))),
                            )
                            .is_ok()
                            && self.backend.link_nodes(src_id, trim_id).is_ok()
                            && self.backend.link_nodes(trim_id, dest_id).is_ok()
                        {
                            self.managed_send_trims.insert(
                                key,
                                super::SendTrimNode {
                                    node_id: trim_id,
                                    src_id,
                                    dest_id,
                                    controller: ctrl,
                                    last_gain_db: gain_db,
                                    last_sample_rate_hz: sample_rate_hz,
                                },
                            );
                        } else {
                            drop(self.backend.destroy_virtual_node(trim_id));
                            self.failed_send_trims.insert(key);
                        }
                    }
                    Err(err) => {
                        warn!(
                            src = src_id.0,
                            dest = dest_id.0,
                            error = %err,
                            "failed to create send trim node"
                        );
                        self.failed_send_trims.insert(key);
                    }
                }
                continue;
            }

            let already_linked = !index.links_between(src_id, dest_id).is_empty();
            if already_linked {
                self.managed_send_links.insert(key, (src_id, dest_id));
                continue;
            }
            match self.backend.link_nodes(src_id, dest_id) {
                Ok(_) => {
                    self.managed_send_links.insert(key, (src_id, dest_id));
                }
                Err(err) => {
                    warn!(
                        src = src_id.0,
                        dest = dest_id.0,
                        error = %err,
                        "failed to link virtual send"
                    );
                }
            }
        }
    }
}

const fn device_kind_to_config(kind: VirtualNodeKind) -> VirtualNodeKindConfig {
    match kind {
        VirtualNodeKind::Sink => VirtualNodeKindConfig::Sink,
        VirtualNodeKind::Source => VirtualNodeKindConfig::Source,
    }
}

const fn device_kind_from_config(kind: VirtualNodeKindConfig) -> VirtualNodeKind {
    match kind {
        VirtualNodeKindConfig::Sink => VirtualNodeKind::Sink,
        VirtualNodeKindConfig::Source => VirtualNodeKind::Source,
    }
}

const fn is_hardware_device(class: MediaClass) -> bool {
    matches!(class, MediaClass::AudioSink | MediaClass::AudioSource)
}

/// Returns the first connected hardware node in `snap` satisfying all matchers in `binding`.
pub(super) fn match_device_binding<'a>(
    binding: &DeviceBindingConfig,
    snap: &'a GraphSnapshot,
) -> Option<&'a PwNode> {
    snap.nodes.iter().find(|node| {
        if !is_hardware_device(node.media_class) || node.klang_managed {
            return false;
        }
        if let Some(kind) = binding.kind {
            let expected = match kind {
                VirtualNodeKindConfig::Sink => MediaClass::AudioSink,
                VirtualNodeKindConfig::Source => MediaClass::AudioSource,
            };
            if node.media_class != expected {
                return false;
            }
        }
        if let Some(pat) = &binding.node_name
            && !glob_matches_ignore_case(pat, &node.name)
        {
            return false;
        }
        if let Some(pat) = &binding.device_serial
            && !node
                .device_serial
                .as_deref()
                .is_some_and(|v| glob_matches_ignore_case(pat, v))
        {
            return false;
        }
        if let Some(pat) = &binding.bluetooth_address
            && !node
                .bluetooth_address
                .as_deref()
                .is_some_and(|v| glob_matches_ignore_case(pat, v))
        {
            return false;
        }
        if let Some(pat) = &binding.description
            && !glob_matches_ignore_case(pat, &node.description)
        {
            return false;
        }
        true
    })
}
