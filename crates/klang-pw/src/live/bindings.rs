//! PipeWire registry object bindings (`default` metadata, `settings` metadata, and audio nodes).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use pipewire as pw;
use pw::core::CoreRc;
use pw::device::Device;
use pw::metadata::Metadata;
use pw::node::Node;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa::param::ParamType;
use pw::spa::utils::dict::DictRef;
use tracing::debug;

use super::parse::{parse_default_node_name, parse_nonzero_u32};
use super::pod::{
    ActiveProfileIndex, build_volume_pod, parse_active_profile_index, parse_profile_pod,
    parse_props_pod,
};
use super::state::{BoundDevice, BoundNode, LiveProxies};
use crate::TARGET_OBJECT_METADATA_KEY;
use crate::model::{GraphSnapshot, NodeId, PwDevice};

pub(super) fn bind_default_metadata(
    registry: &RegistryRc,
    core: &CoreRc,
    global: &GlobalObject<&DictRef>,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let Ok(meta) = registry.bind::<Metadata, _>(global) else {
        return;
    };
    debug!(id = global.id, "bound PipeWire default metadata");
    let proxies_meta = Rc::clone(proxies);
    let graph_meta = Arc::clone(graph);
    let listener = meta
        .add_listener_local()
        .property(move |subject, key, _type_, value| {
            let mut state = proxies_meta.borrow_mut();
            match key {
                Some(TARGET_OBJECT_METADATA_KEY) => {
                    let target = value.filter(|v| !v.is_empty()).map(ToOwned::to_owned);
                    if let Some(ref val) = target {
                        state
                            .metadata_state
                            .target_objects
                            .insert(subject, val.clone());
                    } else {
                        state.metadata_state.target_objects.remove(&subject);
                    }
                    if let Ok(mut guard) = graph_meta.write()
                        && let Some(node) = guard.nodes.iter_mut().find(|n| n.id == NodeId(subject))
                    {
                        node.target_object = target;
                    }
                }
                Some(
                    key_name @ ("default.audio.sink"
                    | "default.configured.audio.sink"
                    | "default.audio.source"
                    | "default.configured.audio.source"),
                ) if subject == 0 => {
                    let parsed = value.and_then(parse_default_node_name);
                    match key_name {
                        "default.audio.sink" => state.metadata_state.default_sink_name = parsed,
                        "default.configured.audio.sink" => {
                            state.metadata_state.configured_sink_name = parsed;
                        }
                        "default.audio.source" => state.metadata_state.default_source_name = parsed,
                        "default.configured.audio.source" => {
                            state.metadata_state.configured_source_name = parsed;
                        }
                        _ => {}
                    }
                    if let Ok(mut guard) = graph_meta.write() {
                        state.metadata_state.resolve_defaults(&mut guard);
                    }
                    state.notify_graph_changed();
                }
                _ => {}
            }
            0
        })
        .register();
    let mut state = proxies.borrow_mut();
    state.default_metadata = Some((meta, listener));
    if state.ready_tx.is_some()
        && let Ok(seq) = core.sync(0)
    {
        state.ready_seq = Some(seq);
    }
}

pub(super) fn bind_settings_metadata(
    registry: &RegistryRc,
    core: &CoreRc,
    global: &GlobalObject<&DictRef>,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let Ok(meta) = registry.bind::<Metadata, _>(global) else {
        return;
    };
    debug!(id = global.id, "bound PipeWire settings metadata");
    let graph_meta = Arc::clone(graph);
    let proxies_meta = Rc::clone(proxies);
    let base_rate = std::cell::Cell::new(None);
    let force_rate = std::cell::Cell::new(None);
    let base_quantum = std::cell::Cell::new(None);
    let force_quantum = std::cell::Cell::new(None);
    let listener = meta
        .add_listener_local()
        .property(move |subject, key, _type_, value| {
            if subject != 0 {
                return 0;
            }
            let parsed = value.and_then(parse_nonzero_u32);
            let mut changed = false;
            if let Ok(mut guard) = graph_meta.write() {
                match key {
                    Some("clock.rate") => {
                        if let Some(rate) = parsed {
                            base_rate.set(Some(rate));
                            if force_rate.get().is_none() && guard.sample_rate != rate {
                                guard.sample_rate = rate;
                                changed = true;
                            }
                        }
                    }
                    Some("clock.force-rate") => {
                        if base_rate.get().is_none() {
                            base_rate.set(Some(guard.sample_rate));
                        }
                        force_rate.set(parsed);
                        if let Some(effective) = force_rate.get().or_else(|| base_rate.get())
                            && guard.sample_rate != effective
                        {
                            guard.sample_rate = effective;
                            changed = true;
                        }
                    }
                    Some("clock.quantum") => {
                        if let Some(quantum) = parsed {
                            base_quantum.set(Some(quantum));
                            if force_quantum.get().is_none() && guard.quantum != quantum {
                                guard.quantum = quantum;
                                changed = true;
                            }
                        }
                    }
                    Some("clock.force-quantum") => {
                        if base_quantum.get().is_none() {
                            base_quantum.set(Some(guard.quantum));
                        }
                        force_quantum.set(parsed);
                        if let Some(effective) = force_quantum.get().or_else(|| base_quantum.get())
                            && guard.quantum != effective
                        {
                            guard.quantum = effective;
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
            if changed {
                proxies_meta.borrow().notify_graph_changed();
            }
            0
        })
        .register();
    let mut state = proxies.borrow_mut();
    state.settings_metadata = Some((meta, listener));
    if state.ready_tx.is_some()
        && let Ok(seq) = core.sync(0)
    {
        state.ready_seq = Some(seq);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "binds PipeWire audio node params and bidirectional sink volume mirroring"
)]
pub(super) fn bind_audio_node(
    registry: &RegistryRc,
    global: &GlobalObject<&DictRef>,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let node_id = NodeId(global.id);
    if proxies.borrow().bound_nodes.contains_key(&node_id) {
        return;
    }
    let Ok(node) = registry.bind::<Node, _>(global) else {
        return;
    };
    let graph_info = Arc::clone(graph);
    let graph_param = Arc::clone(graph);
    let proxies_param = Rc::clone(proxies);
    let listener = node
        .add_listener_local()
        .info(move |info| {
            let Some(props) = info.props() else {
                return;
            };
            let device_serial = props
                .get("device.serial")
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned);
            let bluetooth_address = props
                .get("api.bluez5.address")
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned);
            if (device_serial.is_some() || bluetooth_address.is_some())
                && let Ok(mut guard) = graph_info.write()
                && let Some(n) = guard.nodes.iter_mut().find(|n| n.id == node_id)
            {
                if device_serial.is_some() {
                    n.device_serial = device_serial;
                }
                if bluetooth_address.is_some() {
                    n.bluetooth_address = bluetooth_address;
                }
            }
        })
        .param(move |_seq, param_type, _index, _next, param| {
            if param_type != ParamType::Props {
                return;
            }
            let Some(pod) = param else {
                return;
            };
            let (gain_db, muted) = parse_props_pod(pod);
            if gain_db.is_none() && muted.is_none() {
                return;
            }
            if let Ok(mut guard) = graph_param.write()
                && let Some(n) = guard.nodes.iter_mut().find(|n| n.id == node_id)
            {
                if let Some(db) = gain_db {
                    n.gain_db = db;
                }
                if let Some(m) = muted {
                    n.muted = m;
                }
            }
            proxies_param.borrow().notify_graph_changed();
            let peer_id = proxies_param.borrow().volume_mirrors.get(&node_id).copied();
            if let Some(peer_id) = peer_id {
                // Ignore late echoes of values Klang itself just forwarded to `node_id`.
                let is_echo = {
                    let mut state = proxies_param.borrow_mut();
                    if let Some(&(exp_gain, exp_mute)) = state.mirror_echo.get(&node_id) {
                        let gain_matches = match (exp_gain, gain_db) {
                            (Some(e), Some(g)) => (e - g).abs() <= 0.05,
                            (None, _) => true,
                            (Some(_), None) => false,
                        };
                        let mute_matches = match (exp_mute, muted) {
                            (Some(e), Some(m)) => e == m,
                            (None, _) => true,
                            (Some(_), None) => false,
                        };
                        if gain_matches && mute_matches {
                            state.mirror_echo.remove(&node_id);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if is_echo {
                    return;
                }
                let forward = graph_param.read().ok().and_then(|guard| {
                    let peer = guard.node(peer_id)?;
                    let fwd_gain = gain_db.filter(|&db| (peer.gain_db - db).abs() > 0.05);
                    let fwd_mute = muted.filter(|&m| peer.muted != m);
                    if fwd_gain.is_none() && fwd_mute.is_none() {
                        return None;
                    }
                    let in_ch = guard
                        .ports
                        .iter()
                        .filter(|p| {
                            p.node_id == peer_id
                                && p.direction == crate::model::PortDirection::Input
                        })
                        .count();
                    let channels = if in_ch > 0 {
                        in_ch
                    } else {
                        guard
                            .ports
                            .iter()
                            .filter(|p| {
                                p.node_id == peer_id
                                    && p.direction == crate::model::PortDirection::Output
                            })
                            .count()
                            .max(1)
                    };
                    Some((fwd_gain, fwd_mute, channels))
                });
                if let Some((fwd_gain, fwd_mute, channels)) = forward
                    && let Ok(pod_bytes) = build_volume_pod(fwd_gain, fwd_mute, channels)
                    && let Some(out_pod) = pw::spa::pod::Pod::from_bytes(&pod_bytes)
                {
                    let mut state = proxies_param.borrow_mut();
                    if let Some(bound) = state.bound_nodes.get(&peer_id) {
                        bound.node.set_param(ParamType::Props, 0, out_pod);
                        state.mirror_echo.insert(peer_id, (fwd_gain, fwd_mute));
                    }
                }
            }
        })
        .register();
    node.subscribe_params(&[ParamType::Props]);
    node.enum_params(0, Some(ParamType::Props), 0, u32::MAX);
    proxies.borrow_mut().bound_nodes.insert(
        node_id,
        BoundNode {
            node,
            _listener: listener,
        },
    );
}

pub(super) fn bind_audio_device(
    registry: &RegistryRc,
    global: &GlobalObject<&DictRef>,
    props: &DictRef,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let device_id = NodeId(global.id);
    if proxies.borrow().bound_devices.contains_key(&device_id) {
        return;
    }
    let Ok(device) = registry.bind::<Device, _>(global) else {
        return;
    };
    let name = props
        .get("device.name")
        .map_or_else(|| format!("device-{}", global.id), ToOwned::to_owned);
    let description = props
        .get("device.description")
        .or_else(|| props.get("device.nick"))
        .map_or_else(|| name.clone(), ToOwned::to_owned);

    if let Ok(mut guard) = graph.write() {
        guard.devices.retain(|d| d.id != device_id);
        guard.devices.push(PwDevice {
            id: device_id,
            name,
            description,
            active_profile_index: None,
            profiles: Vec::new(),
        });
    }

    let graph_param = Arc::clone(graph);
    let proxies_param = Rc::clone(proxies);
    let listener = device
        .add_listener_local()
        .param(move |_seq, param_id, index, _next, pod| {
            let Some(pod) = pod else {
                return;
            };
            if let Ok(mut guard) = graph_param.write()
                && let Some(dev) = guard.devices.iter_mut().find(|d| d.id == device_id)
            {
                if param_id == ParamType::Profile {
                    if let Some(active) = parse_active_profile_index(pod) {
                        dev.active_profile_index = match active {
                            ActiveProfileIndex::None => None,
                            ActiveProfileIndex::Index(idx) => Some(idx),
                        };
                    }
                } else if param_id == ParamType::EnumProfile
                    && let Some(profile) = parse_profile_pod(pod)
                {
                    if index == 0 {
                        dev.profiles.clear();
                    }
                    dev.profiles.retain(|p| p.index != profile.index);
                    dev.profiles.push(profile);
                    dev.profiles.sort_by_key(|p| p.index);
                }
            }
            proxies_param.borrow().notify_graph_changed();
        })
        .register();
    device.subscribe_params(&[ParamType::EnumProfile, ParamType::Profile]);
    device.enum_params(0, Some(ParamType::EnumProfile), 0, u32::MAX);
    device.enum_params(0, Some(ParamType::Profile), 0, u32::MAX);
    proxies.borrow_mut().bound_devices.insert(
        device_id,
        BoundDevice {
            device,
            _listener: listener,
        },
    );
}
