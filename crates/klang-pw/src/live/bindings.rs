//! PipeWire registry object bindings (`default` metadata, `settings` metadata, and audio nodes).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use pipewire as pw;
use pw::core::CoreRc;
use pw::device::Device;
use pw::metadata::Metadata;
use pw::node::Node;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa::param::ParamType;
use pw::spa::utils::dict::DictRef;
use tracing::debug;

use super::commands::apply_node_volume_param;
use super::parse::{parse_default_node_name, parse_nonzero_u16, parse_nonzero_u32};
use super::pod::{
    ActiveProfileIndex, parse_active_profile_index, parse_profile_pod, parse_props_pod,
    parse_route_pod,
};
use super::state::{ActiveRoute, BoundDevice, BoundNode, LiveProxies, MirrorEcho, NodeRouteInfo};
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

fn parse_node_route_info(props: &DictRef) -> Option<NodeRouteInfo> {
    let device_id = props.get("device.id")?.parse::<u32>().ok().map(NodeId)?;
    let card_profile_device = props.get("card.profile.device")?.parse::<i32>().ok()?;
    let device_routes = props
        .get("device.routes")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    Some(NodeRouteInfo {
        device_id,
        card_profile_device,
        device_routes,
    })
}

fn handle_node_volume_update(
    node_id: NodeId,
    gain_db: Option<f32>,
    muted: Option<bool>,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    if gain_db.is_none() && muted.is_none() {
        return;
    }
    if let Ok(mut guard) = graph.write()
        && let Some(n) = guard.nodes.iter_mut().find(|n| n.id == node_id)
    {
        if let Some(db) = gain_db {
            n.gain_db = db;
        }
        if let Some(m) = muted {
            n.muted = m;
        }
    }
    proxies.borrow().notify_graph_changed();
    let peer_id = proxies.borrow().volume_mirrors.get(&node_id).copied();
    if let Some(peer_id) = peer_id {
        // Ignore late echoes of values Klang itself just forwarded to `node_id`, as well as
        // pre-mirror default `Props` emitted while a new Device FX insert is still syncing.
        let suppress = {
            let mut state = proxies.borrow_mut();
            if let Some(&entry) = state.mirror_echo.get(&node_id) {
                let (suppress, clear) = entry.evaluate(gain_db, muted, Instant::now());
                if clear {
                    state.mirror_echo.remove(&node_id);
                }
                suppress
            } else {
                false
            }
        };
        if suppress {
            return;
        }
        let forward = graph.read().ok().and_then(|guard| {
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
                    p.node_id == peer_id && p.direction == crate::model::PortDirection::Input
                })
                .count();
            let channels = if in_ch > 0 {
                in_ch
            } else {
                guard
                    .ports
                    .iter()
                    .filter(|p| {
                        p.node_id == peer_id && p.direction == crate::model::PortDirection::Output
                    })
                    .count()
                    .max(1)
            };
            Some((fwd_gain, fwd_mute, channels))
        });
        if let Some((fwd_gain, fwd_mute, channels)) = forward {
            let mut state = proxies.borrow_mut();
            if apply_node_volume_param(&state, peer_id, fwd_gain, fwd_mute, channels).is_ok() {
                let echo = MirrorEcho::forwarded_preserving(
                    fwd_gain,
                    fwd_mute,
                    state.mirror_echo.get(&peer_id),
                    Instant::now(),
                );
                state.mirror_echo.insert(peer_id, echo);
            }
        }
    }
}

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
    let initial_route_info = global.props.and_then(parse_node_route_info);
    let graph_info = Arc::clone(graph);
    let proxies_info = Rc::clone(proxies);
    let graph_param = Arc::clone(graph);
    let proxies_param = Rc::clone(proxies);
    let listener = node
        .add_listener_local()
        .info(move |info| {
            if !info.change_mask().contains(pw::node::NodeChangeMask::PROPS) {
                return;
            }
            let Some(props) = info.props() else {
                return;
            };
            let route_info = parse_node_route_info(props);
            let cached_route = {
                let mut state = proxies_info.borrow_mut();
                if let Some(bound) = state.bound_nodes.get_mut(&node_id) {
                    bound.route_info = route_info;
                }
                route_info.filter(|r| r.device_routes > 0).and_then(|r| {
                    let bound_dev = state.bound_devices.get(&r.device_id)?;
                    if let Some(route) = bound_dev.active_routes.get(&r.card_profile_device) {
                        Some(*route)
                    } else {
                        // Node reports an active device route that is not cached yet (e.g. after
                        // a WirePlumber restart or profile activation). Re-enumerate device routes.
                        bound_dev
                            .device
                            .enum_params(0, Some(ParamType::Route), 0, u32::MAX);
                        None
                    }
                })
            };
            if let Some(route) = cached_route {
                handle_node_volume_update(
                    node_id,
                    route.gain_db,
                    route.muted,
                    &proxies_info,
                    &graph_info,
                );
            }
            let device_serial = props
                .get("device.serial")
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned);
            let bluetooth_address = props
                .get("api.bluez5.address")
                .filter(|v| !v.is_empty())
                .map(ToOwned::to_owned);
            let audio_channels = props.get("audio.channels").and_then(parse_nonzero_u16);
            let mut channels_changed = false;
            if (device_serial.is_some() || bluetooth_address.is_some() || audio_channels.is_some())
                && let Ok(mut guard) = graph_info.write()
                && let Some(n) = guard.nodes.iter_mut().find(|n| n.id == node_id)
            {
                if device_serial.is_some() {
                    n.device_serial = device_serial;
                }
                if bluetooth_address.is_some() {
                    n.bluetooth_address = bluetooth_address;
                }
                if audio_channels.is_some() && n.audio_channels != audio_channels {
                    n.audio_channels = audio_channels;
                    channels_changed = true;
                }
            }
            if channels_changed {
                proxies_info.borrow().notify_graph_changed();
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
            handle_node_volume_update(node_id, gain_db, muted, &proxies_param, &graph_param);
        })
        .register();
    node.subscribe_params(&[ParamType::Props]);
    node.enum_params(0, Some(ParamType::Props), 0, u32::MAX);
    proxies.borrow_mut().bound_nodes.insert(
        node_id,
        BoundNode {
            node,
            _listener: listener,
            route_info: initial_route_info,
        },
    );
}

fn handle_device_route_param(
    device_id: NodeId,
    pod: &pw::spa::pod::Pod,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let Some(route) = parse_route_pod(pod) else {
        return;
    };
    let matched_nodes: Vec<NodeId> = {
        let mut state = proxies.borrow_mut();
        if let Some(bound) = state.bound_devices.get_mut(&device_id) {
            bound.active_routes.insert(
                route.device,
                ActiveRoute {
                    index: route.index,
                    gain_db: route.gain_db,
                    muted: route.muted,
                },
            );
        }
        state
            .bound_nodes
            .iter()
            .filter_map(|(&nid, bn)| {
                let info = bn.route_info?;
                (info.device_id == device_id
                    && info.card_profile_device == route.device
                    && info.device_routes > 0)
                    .then_some(nid)
            })
            .collect()
    };
    if route.gain_db.is_some() || route.muted.is_some() {
        for nid in matched_nodes {
            handle_node_volume_update(nid, route.gain_db, route.muted, proxies, graph);
        }
    }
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
            if param_id == ParamType::Route {
                handle_device_route_param(device_id, pod, &proxies_param, &graph_param);
                return;
            }
            let mut route_refresh = RouteRefreshAction::None;
            if let Ok(mut guard) = graph_param.write()
                && let Some(dev) = guard.devices.iter_mut().find(|d| d.id == device_id)
            {
                if param_id == ParamType::Profile {
                    if let Some(active) = parse_active_profile_index(pod) {
                        let new_profile = match active {
                            ActiveProfileIndex::None => None,
                            ActiveProfileIndex::Index(idx) => Some(idx),
                        };
                        route_refresh =
                            device_route_refresh_action(dev.active_profile_index, new_profile);
                        dev.active_profile_index = new_profile;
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
            if route_refresh != RouteRefreshAction::None
                && let Some(bound) = proxies_param.borrow_mut().bound_devices.get_mut(&device_id)
            {
                bound.active_routes.clear();
                if route_refresh == RouteRefreshAction::ClearAndEnumerate {
                    bound
                        .device
                        .enum_params(0, Some(ParamType::Route), 0, u32::MAX);
                }
            }
            proxies_param.borrow().notify_graph_changed();
        })
        .register();
    device.subscribe_params(&[ParamType::EnumProfile, ParamType::Profile, ParamType::Route]);
    device.enum_params(0, Some(ParamType::EnumProfile), 0, u32::MAX);
    device.enum_params(0, Some(ParamType::Profile), 0, u32::MAX);
    device.enum_params(0, Some(ParamType::Route), 0, u32::MAX);
    proxies.borrow_mut().bound_devices.insert(
        device_id,
        BoundDevice {
            device,
            _listener: listener,
            active_routes: std::collections::HashMap::new(),
        },
    );
}

/// Action to take on a device's cached routes after a `ParamType::Profile` update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteRefreshAction {
    None,
    ClearOnly,
    ClearAndEnumerate,
}

/// Decides how a device `ParamType::Profile` transition should refresh cached `active_routes`.
///
/// Covers initial activation (`None -> Some`), profile switches (`Some(a) -> Some(b)`), and
/// deactivation (`Some(a) -> None`).
fn device_route_refresh_action(prev: Option<u32>, next: Option<u32>) -> RouteRefreshAction {
    if prev == next {
        RouteRefreshAction::None
    } else if next.is_some() {
        RouteRefreshAction::ClearAndEnumerate
    } else {
        RouteRefreshAction::ClearOnly
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_refresh_runs_on_initial_profile_activation_and_switch() {
        assert_eq!(
            device_route_refresh_action(None, None),
            RouteRefreshAction::None
        );
        assert_eq!(
            device_route_refresh_action(None, Some(1)),
            RouteRefreshAction::ClearAndEnumerate
        );
        assert_eq!(
            device_route_refresh_action(Some(1), Some(1)),
            RouteRefreshAction::None
        );
        assert_eq!(
            device_route_refresh_action(Some(1), Some(2)),
            RouteRefreshAction::ClearAndEnumerate
        );
        assert_eq!(
            device_route_refresh_action(Some(2), None),
            RouteRefreshAction::ClearOnly
        );
    }
}
