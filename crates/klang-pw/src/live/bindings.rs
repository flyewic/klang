//! PipeWire registry object bindings (`default` metadata, `settings` metadata, and audio nodes).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use pipewire as pw;
use pw::core::CoreRc;
use pw::metadata::Metadata;
use pw::node::Node;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa::param::ParamType;
use pw::spa::utils::dict::DictRef;
use tracing::debug;

use super::parse::{parse_default_node_name, parse_nonzero_u32};
use super::pod::parse_props_pod;
use super::state::{BoundNode, LiveProxies};
use crate::TARGET_OBJECT_METADATA_KEY;
use crate::model::{GraphSnapshot, NodeId};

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
    let listener = meta
        .add_listener_local()
        .property(move |subject, key, _type_, value| {
            if subject != 0 {
                return 0;
            }
            if let Some(raw) = value
                && let Some(parsed) = parse_nonzero_u32(raw)
                && let Ok(mut guard) = graph_meta.write()
            {
                match key {
                    Some("clock.rate" | "clock.force-rate") => guard.sample_rate = parsed,
                    Some("clock.quantum" | "clock.force-quantum") => guard.quantum = parsed,
                    _ => {}
                }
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
            if (gain_db.is_some() || muted.is_some())
                && let Ok(mut guard) = graph_param.write()
                && let Some(n) = guard.nodes.iter_mut().find(|n| n.id == node_id)
            {
                if let Some(db) = gain_db {
                    n.gain_db = db;
                }
                if let Some(m) = muted {
                    n.muted = m;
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
