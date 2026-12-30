//! Command handlers executed on the PipeWire main-loop thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, RwLock, mpsc};
use std::time::Instant;

use pipewire as pw;
use pw::core::CoreRc;
use pw::link::Link;
use pw::main_loop::MainLoopRc;
use pw::node::Node;
use pw::properties::properties;
use pw::proxy::ProxyT as _;
use pw::registry::RegistryRc;
use pw::spa::param::ParamType;
use pw::spa::pod::Pod;

use tracing::{debug, warn};

use super::PwCommand;
use super::filter::LiveFilter;
use super::pod::{build_profile_pod, build_route_volume_pod, build_volume_pod};
use super::state::{
    AwaitingNode, InsertWiring, LiveProxies, ManagedLink, ManagedNode, MirrorEcho,
    PassiveTapWiring, PendingLinkBatch, PendingVirtualNode,
};
use super::thread::try_complete_awaiting_nodes;
use crate::AudioProcessor;
use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, NodeId, PortDirection, PortId, VirtualNodeKind, VirtualNodeSpec,
    channel_labels,
};
use crate::{MANAGED_PROPERTY, TARGET_OBJECT_METADATA_KEY};

#[expect(
    clippy::too_many_lines,
    reason = "dispatches all PipeWire main-loop commands"
)]
pub(super) fn handle_pw_command(
    cmd: PwCommand,
    mainloop: &MainLoopRc,
    core: &CoreRc,
    registry: &RegistryRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    // Insert filters that failed during a callback are destroyed here, outside any callback,
    // and any processors retired by the real-time thread are reclaimed promptly.
    let retired = {
        let mut state = proxies.borrow_mut();
        for filter in state.filters.values_mut() {
            filter.collect_retired();
        }
        for filter in state.passive_taps.values_mut() {
            filter.collect_retired();
        }
        std::mem::take(&mut state.retired_filters)
    };
    drop(retired);

    match cmd {
        PwCommand::CreateVirtualNode { spec, reply } => {
            create_live_virtual_node(core, proxies, graph, &spec, reply);
        }
        PwCommand::CreateFilterNode { spec, reply } => {
            create_live_filter_node(core, proxies, graph, &spec, &reply);
        }
        PwCommand::CreateDspInsert {
            virtual_id,
            spec,
            reply,
        } => create_dsp_insert(core, proxies, graph, virtual_id, &spec, &reply),
        PwCommand::AttachProcessor {
            node_id,
            processor,
            reply,
        } => drop(reply.send(attach_processor(proxies, node_id, processor))),
        PwCommand::AttachPassiveTap {
            device_id,
            processor,
            reply,
        } => {
            let res = attach_passive_tap(core, proxies, graph, device_id, processor);
            drop(reply.send(res));
        }
        PwCommand::SetVolumeMirror { insert, device } => {
            set_volume_mirror(proxies, graph, insert, device);
        }
        PwCommand::ClearVolumeMirror { insert, device } => {
            let mut state = proxies.borrow_mut();
            state.volume_mirrors.remove(&insert);
            state.volume_mirrors.remove(&device);
            state.mirror_echo.remove(&insert);
            state.mirror_echo.remove(&device);
        }
        PwCommand::DestroyVirtualNode { id, reply } => {
            let (insert, pending) = {
                let mut state = proxies.borrow_mut();
                state.insert_wiring.remove(&id);
                if let Some(peer) = state.volume_mirrors.remove(&id) {
                    state.volume_mirrors.remove(&peer);
                    state.mirror_echo.remove(&peer);
                }
                state.mirror_echo.remove(&id);
                (state.filters.remove(&id), state.pending_filters.remove(&id))
            };
            let had_standalone_filter = insert.is_some();
            drop(insert);
            drop(pending);
            let removed_managed = proxies.borrow_mut().managed_nodes.remove(&id).is_some();
            let res = if removed_managed || had_standalone_filter {
                proxies.borrow_mut().bound_nodes.remove(&id);
                if let Ok(mut guard) = graph.write() {
                    guard.remove_node(id);
                }
                Ok(())
            } else {
                let exists = graph.read().is_ok_and(|guard| guard.node(id).is_some());
                if exists {
                    Err(PwError::NotKlangManaged(id))
                } else {
                    Err(PwError::UnknownNode(id))
                }
            };
            drop(reply.send(res));
        }
        PwCommand::LinkPorts {
            output_node,
            input_node,
            existing_ids,
            pairs,
            reply,
        } => {
            create_live_links(
                core,
                proxies,
                output_node,
                input_node,
                existing_ids,
                &pairs,
                reply,
            );
        }
        PwCommand::DestroyLink { id, reply } => {
            let res = destroy_live_link(registry, proxies, graph, id);
            drop(reply.send(res));
        }
        PwCommand::SetTargetObject {
            stream_node,
            target_object,
            reply,
        } => {
            let res = set_live_target_object(proxies, graph, stream_node, target_object.as_deref());
            drop(reply.send(res));
        }
        PwCommand::SetDefaultNode {
            kind,
            node_name,
            reply,
        } => {
            let res = set_live_default_node(proxies, kind, &node_name);
            drop(reply.send(res));
        }
        PwCommand::SetClock {
            sample_rate,
            quantum,
            reply,
        } => {
            set_live_clock(core, proxies, sample_rate, quantum, reply);
        }
        PwCommand::SetDeviceProfile {
            device_id,
            profile_index,
            reply,
        } => {
            set_live_device_profile(core, proxies, graph, device_id, profile_index, reply);
        }
        PwCommand::SetNodeVolume {
            node_id,
            gain_db,
            muted,
            reply,
        } => {
            set_live_node_volume(core, proxies, graph, node_id, gain_db, muted, reply);
        }
        PwCommand::Shutdown => {
            let shutdown_filters = proxies.borrow_mut().clear_all();
            drop(shutdown_filters);
            mainloop.quit();
        }
    }
}

fn attach_processor(
    proxies: &Rc<RefCell<LiveProxies>>,
    node_id: NodeId,
    processor: Option<Box<dyn AudioProcessor>>,
) -> Result<()> {
    match proxies.borrow_mut().filters.get_mut(&node_id) {
        Some(filter) => filter.attach(processor).map_err(PwError::Backend),
        None => Err(PwError::Backend(format!(
            "node {node_id} has no DSP insert"
        ))),
    }
}

fn attach_passive_tap(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    device_id: NodeId,
    processor: Option<Box<dyn AudioProcessor>>,
) -> Result<()> {
    let Some(processor) = processor else {
        let removed_filter;
        let removed_wiring;
        {
            let mut state = proxies.borrow_mut();
            removed_wiring = state.passive_tap_wiring.remove(&device_id);
            removed_filter = state.passive_taps.remove(&device_id);
        }
        drop(removed_wiring);
        drop(removed_filter);
        return Ok(());
    };

    if let Some(existing) = proxies.borrow_mut().passive_taps.get_mut(&device_id) {
        return existing.attach(Some(processor)).map_err(PwError::Backend);
    }

    let (device_name, channels) = {
        let guard = graph
            .read()
            .map_err(|_err| PwError::Backend("graph lock poisoned".to_owned()))?;
        let node = guard
            .node(device_id)
            .ok_or(PwError::UnknownNode(device_id))?;
        let out_ports = guard
            .ports
            .iter()
            .filter(|p| p.node_id == device_id && p.direction == PortDirection::Output)
            .count();
        let ch = u16::try_from(out_ports.clamp(1, 2)).unwrap_or(2);
        (node.name.clone(), ch)
    };

    let tap_name = format!("klang.tap.{device_name}");
    let (xruns, observed_rate) = {
        let borrow = proxies.borrow();
        (Arc::clone(&borrow.xruns), Arc::clone(&borrow.observed_rate))
    };
    let core_ready = core.clone();
    let proxies_ready = Rc::clone(proxies);
    let graph_ready = Arc::clone(graph);
    let proxies_err = Rc::clone(proxies);
    let mut filter = LiveFilter::create_passive_tap(
        core,
        &tap_name,
        channels,
        xruns,
        observed_rate,
        Box::new(move |tap_node_id| {
            proxies_ready.borrow_mut().passive_tap_wiring.insert(
                device_id,
                PassiveTapWiring {
                    tap_node_id,
                    links: HashMap::new(),
                },
            );
            ensure_passive_tap_links(&core_ready, &proxies_ready, &graph_ready);
        }),
        Box::new(move |msg| {
            warn!(device = device_id.0, error = %msg, "passive telemetry tap failed");
            let mut state = proxies_err.borrow_mut();
            state.passive_tap_wiring.remove(&device_id);
            if let Some(failed) = state.passive_taps.remove(&device_id) {
                state.retired_filters.push(failed);
            }
        }),
    )
    .map_err(PwError::Backend)?;
    if let Err(err) = filter.attach(Some(processor)) {
        proxies.borrow_mut().passive_tap_wiring.remove(&device_id);
        return Err(PwError::Backend(err));
    }
    proxies.borrow_mut().passive_taps.insert(device_id, filter);
    ensure_passive_tap_links(core, proxies, graph);
    Ok(())
}

/// Ensures every registered passive telemetry tap has its hardware output/monitor ports linked
/// once both the hardware node's output ports and the tap's input ports have arrived in `graph`.
pub(super) fn ensure_passive_tap_links(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    type PendingTapLinks = (NodeId, NodeId, Vec<(PortId, PortId)>);
    let pending: Vec<PendingTapLinks> = {
        let state = proxies.borrow();
        if state.passive_tap_wiring.is_empty() {
            return;
        }
        let Ok(guard) = graph.read() else {
            return;
        };
        state
            .passive_tap_wiring
            .iter()
            .filter_map(|(&device_id, wiring)| {
                let missing: Vec<(PortId, PortId)> = guard
                    .match_port_pairs(device_id, wiring.tap_node_id)
                    .into_iter()
                    .filter(|pair| !wiring.links.contains_key(pair))
                    .collect();
                (!missing.is_empty()).then_some((device_id, wiring.tap_node_id, missing))
            })
            .collect()
    };

    for (device_id, tap_node_id, pairs) in pending {
        for (out_port, in_port) in pairs {
            let props = properties! {
                "link.output.node" => device_id.0.to_string().as_str(),
                "link.output.port" => out_port.0.to_string().as_str(),
                "link.input.node" => tap_node_id.0.to_string().as_str(),
                "link.input.port" => in_port.0.to_string().as_str(),
                "object.linger" => "false",
                MANAGED_PROPERTY => "true",
            };
            if let Ok(link) = core.create_object::<Link>("link-factory", &props) {
                let listener = link.upcast_ref().add_listener_local().register();
                if let Some(wiring) = proxies.borrow_mut().passive_tap_wiring.get_mut(&device_id) {
                    wiring.links.insert(
                        (out_port, in_port),
                        ManagedLink {
                            _link: link,
                            _listener: listener,
                        },
                    );
                }
            }
        }
    }
}

fn create_live_virtual_node(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    spec: &VirtualNodeSpec,
    reply: mpsc::Sender<Result<NodeId>>,
) {
    let media_class = match spec.kind {
        VirtualNodeKind::Sink => "Audio/Sink",
        VirtualNodeKind::Source => "Audio/Source/Virtual",
    };
    let labels = channel_labels(spec.channels);
    let positions = format!("[ {} ]", labels.join(" "));
    let channels_str = spec.channels.to_string();
    let props = properties! {
        "factory.name" => "support.null-audio-sink",
        "node.name" => spec.node_name.as_str(),
        "node.description" => spec.description.as_str(),
        "media.class" => media_class,
        "audio.channels" => channels_str.as_str(),
        "audio.position" => positions.as_str(),
        "node.passive" => "true",
        // Sinks apply fader, mute, pan, and mono post-DSP inside DspNodeProcessor; keep the
        // adapter's monitor ports at unity so the PipeWire volume acts as a control value only.
        "monitor.channel-volumes" => "false",
        // Prevent WirePlumber's state-stream.lua from saving/restoring stale stream-properties
        // volumes onto Klang-managed virtual nodes and Device FX inserts across reboots.
        "state.restore-props" => "false",
        "state.restore-target" => "false",
        "object.linger" => "false",
        MANAGED_PROPERTY => "true",
    };

    let node = match core.create_object::<Node>("adapter", &props) {
        Ok(node) => node,
        Err(err) => {
            drop(reply.send(Err(PwError::Backend(format!(
                "create_object adapter failed: {err}"
            )))));
            return;
        }
    };

    let proxy_id = node.upcast_ref().id();
    let expected_ports = usize::from(spec.channels) * 2;
    let proxies_bound = Rc::clone(proxies);
    let proxies_err = Rc::clone(proxies);
    let graph_bound = Arc::clone(graph);
    let core_bound = core.clone();

    let listener = node
        .upcast_ref()
        .add_listener_local()
        .bound(move |global_id| {
            let global_node_id = NodeId(global_id);
            let Some(mut pending) = proxies_bound.borrow_mut().pending_nodes.remove(&proxy_id)
            else {
                return;
            };
            let sync_seq = core_bound.sync(0).ok();
            let reply_tx = pending.reply.take();
            proxies_bound.borrow_mut().managed_nodes.insert(
                global_node_id,
                ManagedNode {
                    _node: pending.node,
                    _listener: pending.listener,
                },
            );
            if let Some(tx) = reply_tx {
                proxies_bound
                    .borrow_mut()
                    .awaiting_nodes
                    .push(AwaitingNode {
                        global_id: global_node_id,
                        expected_ports: pending.expected_ports,
                        sync_seq,
                        synced: false,
                        hidden: false,
                        reply: tx,
                    });
                try_complete_awaiting_nodes(&proxies_bound, &graph_bound, None);
            }
        })
        .error(move |_seq, _res, message| {
            if let Some(mut pending) = proxies_err.borrow_mut().pending_nodes.remove(&proxy_id)
                && let Some(tx) = pending.reply.take()
            {
                drop(tx.send(Err(PwError::Backend(format!(
                    "virtual node proxy error: {message}"
                )))));
            }
        })
        .register();

    proxies.borrow_mut().pending_nodes.insert(
        proxy_id,
        PendingVirtualNode {
            node,
            listener,
            expected_ports,
            reply: Some(reply),
        },
    );
}

/// Tracks whether `LiveFilter::create`'s `pw_filter_connect` fired a callback synchronously
/// before `create_dsp_insert` could store the filter in `pending_filters`.
#[derive(Clone, Copy)]
enum FilterInitState {
    Pending,
    Ready,
    Failed,
}

/// Creates the hidden DSP insert filter for `virtual_id` and replies with the filter's node ID
/// once PipeWire has registered it and all of its ports.
/// Creates a standalone hidden `pw_filter` node (e.g. a per-send gain trim) with no
/// `media.class` and no backing null-audio-sink adapter so it never appears in desktop device
/// pickers.
fn create_live_filter_node(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    spec: &VirtualNodeSpec,
    reply: &mpsc::Sender<Result<NodeId>>,
) {
    let expected_ports = usize::from(spec.channels) * 2;
    let init_state = Rc::new(Cell::new(FilterInitState::Pending));
    let resolved_id = Rc::new(Cell::new(None::<NodeId>));
    // Temporary key in `pending_filters` until PipeWire assigns the global node ID.
    let temp_key =
        NodeId(u32::MAX - u32::try_from(proxies.borrow().pending_filters.len()).unwrap_or(0));

    let ready_proxies = Rc::clone(proxies);
    let ready_graph = Arc::clone(graph);
    let ready_core = core.clone();
    let ready_reply = reply.clone();
    let ready_init = Rc::clone(&init_state);
    let ready_id_cell = Rc::clone(&resolved_id);
    let on_ready = Box::new(move |filter_id: NodeId| {
        ready_init.set(FilterInitState::Ready);
        ready_id_cell.set(Some(filter_id));
        let sync_seq = ready_core.sync(0).ok();
        {
            let mut state = ready_proxies.borrow_mut();
            if let Some(filter) = state.pending_filters.remove(&temp_key) {
                state.filters.insert(filter_id, filter);
            }
            state.awaiting_nodes.push(AwaitingNode {
                global_id: filter_id,
                expected_ports,
                sync_seq,
                synced: false,
                hidden: false,
                reply: ready_reply,
            });
        }
        try_complete_awaiting_nodes(&ready_proxies, &ready_graph, None);
    });

    let error_proxies = Rc::clone(proxies);
    let error_reply = reply.clone();
    let error_init = Rc::clone(&init_state);
    let on_error = Box::new(move |message: String| {
        error_init.set(FilterInitState::Failed);
        let mut state = error_proxies.borrow_mut();
        if let Some(filter) = state.pending_filters.remove(&temp_key) {
            state.retired_filters.push(filter);
        }
        drop(error_reply.send(Err(PwError::Backend(format!(
            "standalone filter node failed: {message}"
        )))));
    });

    let (xruns, observed_rate) = {
        let borrow = proxies.borrow();
        (Arc::clone(&borrow.xruns), Arc::clone(&borrow.observed_rate))
    };
    match LiveFilter::create_standalone(core, spec, xruns, observed_rate, on_ready, on_error) {
        Ok(filter) => match init_state.get() {
            FilterInitState::Pending => {
                proxies
                    .borrow_mut()
                    .pending_filters
                    .insert(temp_key, filter);
            }
            FilterInitState::Ready => {
                if let Some(filter_id) = resolved_id.get() {
                    proxies.borrow_mut().filters.insert(filter_id, filter);
                }
            }
            FilterInitState::Failed => {
                drop(filter);
            }
        },
        Err(message) => drop(reply.send(Err(PwError::Backend(message)))),
    }
}

fn create_dsp_insert(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    virtual_id: NodeId,
    spec: &VirtualNodeSpec,
    reply: &mpsc::Sender<Result<NodeId>>,
) {
    let expected_ports = usize::from(spec.channels) * 2;
    let kind = spec.kind;
    let init_state = Rc::new(Cell::new(FilterInitState::Pending));

    let ready_proxies = Rc::clone(proxies);
    let ready_graph = Arc::clone(graph);
    let ready_core = core.clone();
    let ready_reply = reply.clone();
    let ready_init = Rc::clone(&init_state);
    let on_ready = Box::new(move |filter_id: NodeId| {
        ready_init.set(FilterInitState::Ready);
        let sync_seq = ready_core.sync(0).ok();
        {
            let mut state = ready_proxies.borrow_mut();
            if let Some(filter) = state.pending_filters.remove(&virtual_id) {
                state.filters.insert(virtual_id, filter);
            }
            state.insert_wiring.insert(
                virtual_id,
                InsertWiring {
                    filter_id,
                    kind,
                    links: HashMap::new(),
                },
            );
            state.awaiting_nodes.push(AwaitingNode {
                global_id: filter_id,
                expected_ports,
                sync_seq,
                synced: false,
                hidden: true,
                reply: ready_reply,
            });
        }
        ensure_insert_links(&ready_core, &ready_proxies, &ready_graph);
        try_complete_awaiting_nodes(&ready_proxies, &ready_graph, None);
    });

    let error_proxies = Rc::clone(proxies);
    let error_reply = reply.clone();
    let error_init = Rc::clone(&init_state);
    let on_error = Box::new(move |message: String| {
        error_init.set(FilterInitState::Failed);
        let mut state = error_proxies.borrow_mut();
        if let Some(filter) = state.pending_filters.remove(&virtual_id) {
            state.retired_filters.push(filter);
        }
        drop(error_reply.send(Err(PwError::Backend(format!(
            "DSP insert for node {virtual_id} failed: {message}"
        )))));
    });

    let (xruns, observed_rate) = {
        let borrow = proxies.borrow();
        (Arc::clone(&borrow.xruns), Arc::clone(&borrow.observed_rate))
    };
    match LiveFilter::create(core, spec, xruns, observed_rate, on_ready, on_error) {
        Ok(filter) => match init_state.get() {
            FilterInitState::Pending => {
                proxies
                    .borrow_mut()
                    .pending_filters
                    .insert(virtual_id, filter);
            }
            FilterInitState::Ready => {
                proxies.borrow_mut().filters.insert(virtual_id, filter);
            }
            FilterInitState::Failed => {
                drop(filter);
            }
        },
        Err(message) => drop(reply.send(Err(PwError::Backend(message)))),
    }
}

fn create_link_object(
    core: &CoreRc,
    output_node: NodeId,
    output_port: PortId,
    input_node: NodeId,
    input_port: PortId,
) -> std::result::Result<Link, pw::Error> {
    let out_node_str = output_node.0.to_string();
    let out_port_str = output_port.0.to_string();
    let in_node_str = input_node.0.to_string();
    let in_port_str = input_port.0.to_string();
    let props = properties! {
        "link.output.node" => out_node_str.as_str(),
        "link.output.port" => out_port_str.as_str(),
        "link.input.node" => in_node_str.as_str(),
        "link.input.port" => in_port_str.as_str(),
        "object.linger" => "false",
    };
    core.create_object::<Link>("link-factory", &props)
}

/// Creates every missing internal link between registered inserts and their virtual nodes.
///
/// Runs whenever a port or insert registers, so wiring completes however late the virtual
/// node's ports appear and is restored if PipeWire recreates them.
pub(super) fn ensure_insert_links(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let missing: Vec<(NodeId, NodeId, NodeId, PortId, PortId)> = {
        let Ok(guard) = graph.read() else {
            return;
        };
        let state = proxies.borrow();
        state
            .insert_wiring
            .iter()
            .flat_map(|(&virtual_id, wiring)| {
                let (from, to) = wiring.hop(virtual_id);
                // Wait for both port sets: a lone port would trigger `match_port_pairs`'
                // mono-to-stereo fan-out and cross-wire the channels.
                let count = |node: NodeId, direction: PortDirection| {
                    guard
                        .ports
                        .iter()
                        .filter(|p| p.node_id == node && p.direction == direction)
                        .count()
                };
                let complete =
                    count(from, PortDirection::Output) == count(to, PortDirection::Input);
                let pairs = if complete {
                    guard.match_port_pairs(from, to)
                } else {
                    Vec::new()
                };
                pairs
                    .into_iter()
                    .filter(|pair| {
                        !wiring.links.contains_key(pair)
                            && !guard
                                .links
                                .iter()
                                .any(|l| l.output_port == pair.0 && l.input_port == pair.1)
                    })
                    .map(move |(out_port, in_port)| (virtual_id, from, to, out_port, in_port))
            })
            .collect()
    };

    for (virtual_id, from, to, out_port, in_port) in missing {
        let link = match create_link_object(core, from, out_port, to, in_port) {
            Ok(link) => link,
            Err(err) => {
                warn!(node = virtual_id.0, error = %err, "failed to link DSP insert");
                continue;
            }
        };
        let listener = link
            .upcast_ref()
            .add_listener_local()
            .error(move |_seq, _res, message| {
                warn!(node = virtual_id.0, %message, "DSP insert link failed");
            })
            .register();
        if let Some(wiring) = proxies.borrow_mut().insert_wiring.get_mut(&virtual_id) {
            wiring.links.insert(
                (out_port, in_port),
                ManagedLink {
                    _link: link,
                    _listener: listener,
                },
            );
        }
    }
}

fn create_live_links(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    output_node: NodeId,
    input_node: NodeId,
    existing_ids: Vec<LinkId>,
    pairs: &[(PortId, PortId)],
    reply: mpsc::Sender<Result<Vec<LinkId>>>,
) {
    let mut proxy_ids = Vec::with_capacity(pairs.len());

    for &(output_port, input_port) in pairs {
        let link = match create_link_object(core, output_node, output_port, input_node, input_port)
        {
            Ok(link) => link,
            Err(err) => {
                let mut state = proxies.borrow_mut();
                for created_id in &proxy_ids {
                    state.pending_links.remove(created_id);
                }
                drop(state);
                drop(reply.send(Err(PwError::Backend(format!(
                    "create_object link-factory failed: {err}"
                )))));
                return;
            }
        };
        let proxy_id = link.upcast_ref().id();
        let proxies_bound = Rc::clone(proxies);
        let proxies_err = Rc::clone(proxies);
        let listener = link
            .upcast_ref()
            .add_listener_local()
            .bound(move |global_id| {
                let global_link_id = LinkId(global_id);
                let mut state = proxies_bound.borrow_mut();
                if let Some(managed) = state.pending_links.remove(&proxy_id) {
                    state.links.insert(global_link_id, managed);
                }
                for batch in &mut state.pending_link_batches {
                    if batch.proxy_ids.contains(&proxy_id) {
                        batch.resolved_ids.insert(proxy_id, global_link_id);
                    }
                }
            })
            .error(move |_seq, _res, message| {
                let mut state = proxies_err.borrow_mut();
                state.pending_links.remove(&proxy_id);
                for batch in &mut state.pending_link_batches {
                    if batch.proxy_ids.contains(&proxy_id) && batch.error.is_none() {
                        batch.error = Some(format!("link proxy error: {message}"));
                    }
                }
            })
            .register();
        proxies.borrow_mut().pending_links.insert(
            proxy_id,
            ManagedLink {
                _link: link,
                _listener: listener,
            },
        );
        proxy_ids.push(proxy_id);
    }

    match core.sync(0) {
        Ok(sync_seq) => {
            proxies
                .borrow_mut()
                .pending_link_batches
                .push(PendingLinkBatch {
                    sync_seq,
                    existing_ids,
                    proxy_ids,
                    resolved_ids: HashMap::new(),
                    error: None,
                    reply,
                });
        }
        Err(err) => {
            let mut state = proxies.borrow_mut();
            for created_id in &proxy_ids {
                state.pending_links.remove(created_id);
            }
            drop(state);
            drop(reply.send(Err(PwError::Backend(format!(
                "PipeWire sync after link creation failed: {err}"
            )))));
        }
    }
}

fn destroy_live_link(
    registry: &RegistryRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    id: LinkId,
) -> Result<()> {
    let owned_link = proxies.borrow_mut().links.remove(&id);
    let in_graph = graph
        .read()
        .is_ok_and(|guard| guard.links.iter().any(|l| l.id == id));

    if owned_link.is_none() && !in_graph {
        return Err(PwError::UnknownLink(id));
    }

    if owned_link.is_none() {
        registry
            .destroy_global(id.0)
            .into_result()
            .map_err(|errno| {
                PwError::Backend(format!("destroy_global failed for link {id}: {errno}"))
            })?;
    }

    if let Ok(mut guard) = graph.write() {
        guard.links.retain(|l| l.id != id);
    }
    Ok(())
}

/// Returns every link in `snap` attached to `stream_node` whose peer does not match
/// `target_object`. When `target_object` is `None`, all links attached to `stream_node` are
/// considered stale so WirePlumber can re-link the stream to the default target.
fn stale_stream_links(
    snap: &GraphSnapshot,
    stream_node: NodeId,
    target_object: Option<&str>,
) -> Vec<LinkId> {
    snap.links
        .iter()
        .filter_map(|link| {
            let peer_id = if link.output_node == stream_node {
                link.input_node
            } else if link.input_node == stream_node {
                link.output_node
            } else {
                return None;
            };
            let matches_target = target_object.is_some_and(|target| {
                peer_id.0.to_string() == target
                    || snap.node(peer_id).is_some_and(|peer| peer.name == target)
            });
            (!matches_target).then_some(link.id)
        })
        .collect()
}

fn set_live_target_object(
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    stream_node: NodeId,
    target_object: Option<&str>,
) -> Result<()> {
    let stale_links = {
        let guard = graph
            .read()
            .map_err(|_err| PwError::Backend("PipeWire graph lock poisoned".to_owned()))?;
        if guard.node(stream_node).is_none() {
            return Err(PwError::UnknownNode(stream_node));
        }
        stale_stream_links(&guard, stream_node, target_object)
    };

    let mut dropped_links = Vec::new();
    let mut dropped_ids = Vec::new();
    {
        let mut state = proxies.borrow_mut();
        let Some((meta, _)) = state.default_metadata.as_ref() else {
            return Err(PwError::Backend(
                "PipeWire default metadata object not available".to_owned(),
            ));
        };
        // Clear legacy `target.node` metadata so it never shadows `target.object` in WirePlumber.
        meta.set_property(stream_node.0, "target.node", None, None);
        meta.set_property(
            stream_node.0,
            TARGET_OBJECT_METADATA_KEY,
            target_object.map(|_| "Spa:String"),
            target_object,
        );
        // Drop any `klangd`-owned links (e.g. created by `move_traffic` for Device FX) still
        // pinning this stream to another node so WirePlumber can re-link it to the new target.
        for link_id in stale_links {
            if let Some(link) = state.links.remove(&link_id) {
                dropped_ids.push(link_id);
                dropped_links.push(link);
            }
        }
    }
    drop(dropped_links);

    if let Ok(mut guard) = graph.write() {
        if let Some(node) = guard.nodes.iter_mut().find(|n| n.id == stream_node) {
            node.target_object = target_object.map(ToOwned::to_owned);
        }
        if !dropped_ids.is_empty() {
            guard.links.retain(|l| !dropped_ids.contains(&l.id));
        }
    }
    Ok(())
}

fn set_live_clock(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    sample_rate: Option<u32>,
    quantum: Option<u32>,
    reply: mpsc::Sender<Result<()>>,
) {
    {
        let borrow = proxies.borrow();
        let Some((meta, _)) = borrow.settings_metadata.as_ref() else {
            drop(reply.send(Err(PwError::Backend(
                "PipeWire settings metadata object not available".to_owned(),
            ))));
            return;
        };
        if let Some(rate) = sample_rate {
            let val = rate.to_string();
            meta.set_property(0, "clock.force-rate", Some("Spa:Int"), Some(val.as_str()));
        }
        if let Some(q) = quantum {
            let val = q.to_string();
            meta.set_property(
                0,
                "clock.force-quantum",
                Some("Spa:Int"),
                Some(val.as_str()),
            );
        }
    }
    match core.sync(0) {
        Ok(seq) => {
            proxies.borrow_mut().pending_syncs.push((seq, reply));
        }
        Err(err) => {
            drop(reply.send(Err(PwError::Backend(format!(
                "PipeWire sync after clock metadata update failed: {err}"
            )))));
        }
    }
}

fn set_live_default_node(
    proxies: &Rc<RefCell<LiveProxies>>,
    kind: VirtualNodeKind,
    node_name: &str,
) -> Result<()> {
    let borrow = proxies.borrow();
    let Some((meta, _)) = borrow.default_metadata.as_ref() else {
        return Err(PwError::Backend(
            "PipeWire default metadata object not available".to_owned(),
        ));
    };
    let key = match kind {
        VirtualNodeKind::Sink => "default.configured.audio.sink",
        VirtualNodeKind::Source => "default.configured.audio.source",
    };
    let json = serde_json::json!({ "name": node_name }).to_string();
    meta.set_property(0, key, Some("Spa:String:JSON"), Some(json.as_str()));
    Ok(())
}

fn set_volume_mirror(
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    insert: NodeId,
    device: NodeId,
) {
    {
        let mut state = proxies.borrow_mut();
        state.volume_mirrors.insert(insert, device);
        state.volume_mirrors.insert(device, insert);
    }
    let initial = graph.read().ok().and_then(|guard| {
        guard
            .node(device)
            .map(|n| (n.gain_db, n.muted, node_channel_count(&guard, insert)))
    });
    if let Some((gain_db, muted, channels)) = initial {
        let mut state = proxies.borrow_mut();
        if apply_node_volume_param(&state, insert, Some(gain_db), Some(muted), channels).is_ok() {
            state.mirror_echo.insert(
                insert,
                MirrorEcho::initial_sync(Some(gain_db), Some(muted), Instant::now()),
            );
        }
    }
}

/// Resolves `(device_id, route_index, card_profile_device)` when `node_id` is a routed hardware
/// node whose parent PipeWire `Device` is bound with a matching active `Route`.
fn resolve_node_route(state: &LiveProxies, node_id: NodeId) -> Option<(NodeId, i32, i32)> {
    let info = state.bound_nodes.get(&node_id)?.route_info?;
    if info.device_routes == 0 {
        return None;
    }
    let route_index = state
        .bound_devices
        .get(&info.device_id)?
        .active_routes
        .get(&info.card_profile_device)?
        .index;
    Some((info.device_id, route_index, info.card_profile_device))
}

/// Writes volume/mute to `node_id`, using the parent PipeWire `Device`'s `ParamType::Route` for
/// routed ALSA hardware nodes and falling back to `Node` `ParamType::Props` otherwise.
pub(super) fn apply_node_volume_param(
    state: &LiveProxies,
    node_id: NodeId,
    gain_db: Option<f32>,
    muted: Option<bool>,
    channels: usize,
) -> Result<()> {
    if !state.bound_nodes.contains_key(&node_id) {
        return Err(PwError::UnknownNode(node_id));
    }
    if let Some((device_id, route_index, route_device)) = resolve_node_route(state, node_id) {
        debug!(
            node = node_id.0,
            device = device_id.0,
            route_index,
            route_device,
            ?gain_db,
            ?muted,
            "writing volume/mute via PipeWire Device Route"
        );
        let pod_bytes =
            build_route_volume_pod(route_index, route_device, gain_db, muted, channels)?;
        let pod = Pod::from_bytes(&pod_bytes).ok_or_else(|| {
            PwError::Backend("failed to construct SPA Route Pod for volume update".to_owned())
        })?;
        if let Some(bound_dev) = state.bound_devices.get(&device_id) {
            bound_dev.device.set_param(ParamType::Route, 0, pod);
            return Ok(());
        }
    }
    debug!(
        node = node_id.0,
        route_info = ?state.bound_nodes.get(&node_id).and_then(|b| b.route_info),
        ?gain_db,
        ?muted,
        "writing volume/mute via PipeWire Node Props"
    );
    let pod_bytes = build_volume_pod(gain_db, muted, channels)?;
    let pod = Pod::from_bytes(&pod_bytes).ok_or_else(|| {
        PwError::Backend("failed to construct SPA Props Pod for volume update".to_owned())
    })?;
    let bound = state
        .bound_nodes
        .get(&node_id)
        .ok_or(PwError::UnknownNode(node_id))?;
    bound.node.set_param(ParamType::Props, 0, pod);
    Ok(())
}

fn node_channel_count(guard: &GraphSnapshot, node_id: NodeId) -> usize {
    let count = guard
        .ports
        .iter()
        .filter(|p| p.node_id == node_id && p.direction == PortDirection::Input)
        .count();
    if count > 0 {
        count
    } else {
        guard
            .ports
            .iter()
            .filter(|p| p.node_id == node_id && p.direction == PortDirection::Output)
            .count()
            .max(1)
    }
}

fn set_live_node_volume(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    node_id: NodeId,
    gain_db: Option<f32>,
    muted: Option<bool>,
    reply: mpsc::Sender<Result<()>>,
) {
    let channels = graph
        .read()
        .ok()
        .map_or(2, |guard| node_channel_count(&guard, node_id));

    let apply_result = {
        let state = proxies.borrow();
        apply_node_volume_param(&state, node_id, gain_db, muted, channels)
    };
    if let Err(err) = apply_result {
        drop(reply.send(Err(err)));
        return;
    }

    match core.sync(0) {
        Ok(seq) => {
            proxies.borrow_mut().pending_syncs.push((seq, reply));
        }
        Err(err) => {
            drop(reply.send(Err(PwError::Backend(format!(
                "PipeWire sync after set_param failed: {err}"
            )))));
        }
    }
}

fn set_live_device_profile(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    device_id: NodeId,
    profile_index: u32,
    reply: mpsc::Sender<Result<()>>,
) {
    if let Ok(guard) = graph.read()
        && let Some(dev) = guard.devices.iter().find(|d| d.id == device_id)
        && !dev.profiles.iter().any(|p| p.index == profile_index)
    {
        drop(reply.send(Err(PwError::InvalidSpec(format!(
            "profile index {profile_index} not found on device {device_id}"
        )))));
        return;
    }
    let pod_bytes = match build_profile_pod(profile_index) {
        Ok(bytes) => bytes,
        Err(err) => {
            drop(reply.send(Err(err)));
            return;
        }
    };
    let Some(pod) = Pod::from_bytes(&pod_bytes) else {
        drop(reply.send(Err(PwError::Backend(
            "failed to construct SPA Profile Pod".to_owned(),
        ))));
        return;
    };

    {
        let state = proxies.borrow();
        let Some(bound) = state.bound_devices.get(&device_id) else {
            drop(reply.send(Err(PwError::UnknownNode(device_id))));
            return;
        };
        bound.device.set_param(ParamType::Profile, 0, pod);
    }

    match core.sync(0) {
        Ok(seq) => {
            proxies.borrow_mut().pending_syncs.push((seq, reply));
        }
        Err(err) => {
            drop(reply.send(Err(PwError::Backend(format!(
                "PipeWire sync after device set_param failed: {err}"
            )))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaClass, PwLink, PwNode};

    fn test_node(id: u32, name: &str, media_class: MediaClass) -> PwNode {
        PwNode {
            id: NodeId(id),
            name: name.to_owned(),
            description: name.to_owned(),
            media_class,
            klang_managed: false,
            passive: false,
            application_name: None,
            media_name: None,
            binary: None,
            media_role: None,
            pid: None,
            icon_name: None,
            target_object: None,
            device_serial: None,
            bluetooth_address: None,
            audio_channels: Some(2),
            gain_db: 0.0,
            muted: false,
        }
    }

    #[test]
    fn stale_stream_links_identifies_links_to_other_targets() {
        let snap = GraphSnapshot {
            sample_rate: 48_000,
            quantum: 256,
            default_sink: None,
            default_source: None,
            nodes: vec![
                test_node(10, "firefox", MediaClass::StreamOutputAudio),
                test_node(20, "klang.sink.fx.a50", MediaClass::VirtualSink),
                test_node(30, "alsa_output.alc1200", MediaClass::AudioSink),
                test_node(40, "obs-mic", MediaClass::StreamInputAudio),
                test_node(50, "klang.source.fx.a50", MediaClass::VirtualSource),
                test_node(60, "alsa_input.alc1200", MediaClass::AudioSource),
                test_node(70, "spotify", MediaClass::StreamOutputAudio),
            ],
            ports: Vec::new(),
            links: vec![
                PwLink {
                    id: LinkId(1),
                    output_node: NodeId(10),
                    output_port: PortId(100),
                    input_node: NodeId(20),
                    input_port: PortId(200),
                },
                PwLink {
                    id: LinkId(2),
                    output_node: NodeId(10),
                    output_port: PortId(101),
                    input_node: NodeId(30),
                    input_port: PortId(300),
                },
                // Capture stream links (input side)
                PwLink {
                    id: LinkId(3),
                    output_node: NodeId(50),
                    output_port: PortId(500),
                    input_node: NodeId(40),
                    input_port: PortId(400),
                },
                PwLink {
                    id: LinkId(4),
                    output_node: NodeId(60),
                    output_port: PortId(600),
                    input_node: NodeId(40),
                    input_port: PortId(401),
                },
                // Unrelated stream already linked only to target 30
                PwLink {
                    id: LinkId(5),
                    output_node: NodeId(70),
                    output_port: PortId(700),
                    input_node: NodeId(30),
                    input_port: PortId(301),
                },
            ],
            devices: Vec::new(),
        };

        assert_eq!(
            stale_stream_links(&snap, NodeId(10), Some("alsa_output.alc1200")),
            vec![LinkId(1)]
        );
        assert_eq!(
            stale_stream_links(&snap, NodeId(10), Some("30")),
            vec![LinkId(1)]
        );
        assert_eq!(
            stale_stream_links(&snap, NodeId(10), None),
            vec![LinkId(1), LinkId(2)]
        );
        // Capture stream (input side): drops only the link from the non-matching source.
        assert_eq!(
            stale_stream_links(&snap, NodeId(40), Some("alsa_input.alc1200")),
            vec![LinkId(3)]
        );
        assert_eq!(
            stale_stream_links(&snap, NodeId(40), Some("60")),
            vec![LinkId(3)]
        );
        assert_eq!(
            stale_stream_links(&snap, NodeId(40), None),
            vec![LinkId(3), LinkId(4)]
        );
        // All attached links already match target: empty result.
        assert_eq!(
            stale_stream_links(&snap, NodeId(70), Some("alsa_output.alc1200")),
            []
        );
    }
}
