//! Command handlers executed on the PipeWire main-loop thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, RwLock, mpsc};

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

use super::PwCommand;
use super::pod::build_volume_pod;
use super::state::{
    AwaitingNode, LiveProxies, ManagedLink, ManagedNode, PendingLinkBatch, PendingVirtualNode,
};
use super::thread::try_complete_awaiting_nodes;
use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, NodeId, PortDirection, PortId, VirtualNodeKind, VirtualNodeSpec,
};
use crate::{MANAGED_PROPERTY, TARGET_OBJECT_METADATA_KEY};

pub(super) fn handle_pw_command(
    cmd: PwCommand,
    mainloop: &MainLoopRc,
    core: &CoreRc,
    registry: &RegistryRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    match cmd {
        PwCommand::CreateVirtualNode { spec, reply } => {
            create_live_virtual_node(core, proxies, graph, &spec, reply);
        }
        PwCommand::DestroyVirtualNode { id, reply } => {
            let res = if proxies.borrow_mut().managed_nodes.remove(&id).is_some() {
                proxies.borrow_mut().bound_nodes.remove(&id);
                if let Ok(mut guard) = graph.write() {
                    guard.nodes.retain(|n| n.id != id);
                    guard.ports.retain(|p| p.node_id != id);
                    guard
                        .links
                        .retain(|l| l.output_node != id && l.input_node != id);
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
        PwCommand::SetNodeVolume {
            node_id,
            gain_db,
            muted,
            reply,
        } => {
            set_live_node_volume(core, proxies, graph, node_id, gain_db, muted, reply);
        }
        PwCommand::Shutdown => {
            proxies.borrow_mut().clear_all();
            mainloop.quit();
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
    let positions = if spec.channels == 1 {
        "[ MONO ]"
    } else {
        "[ FL FR ]"
    };
    let channels_str = spec.channels.to_string();
    let props = properties! {
        "factory.name" => "support.null-audio-sink",
        "node.name" => spec.node_name.as_str(),
        "node.description" => spec.description.as_str(),
        "media.class" => media_class,
        "audio.channels" => channels_str.as_str(),
        "audio.position" => positions,
        "node.passive" => "true",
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

fn create_live_links(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    output_node: NodeId,
    input_node: NodeId,
    existing_ids: Vec<LinkId>,
    pairs: &[(PortId, PortId)],
    reply: mpsc::Sender<Result<Vec<LinkId>>>,
) {
    let out_node_str = output_node.0.to_string();
    let in_node_str = input_node.0.to_string();
    let mut proxy_ids = Vec::with_capacity(pairs.len());

    for &(output_port, input_port) in pairs {
        let out_port_str = output_port.0.to_string();
        let in_port_str = input_port.0.to_string();
        let props = properties! {
            "link.output.node" => out_node_str.as_str(),
            "link.output.port" => out_port_str.as_str(),
            "link.input.node" => in_node_str.as_str(),
            "link.input.port" => in_port_str.as_str(),
            "object.linger" => "false",
        };
        let link = match core.create_object::<Link>("link-factory", &props) {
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

fn set_live_target_object(
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    stream_node: NodeId,
    target_object: Option<&str>,
) -> Result<()> {
    if graph
        .read()
        .map_err(|_err| PwError::Backend("PipeWire graph lock poisoned".to_owned()))?
        .node(stream_node)
        .is_none()
    {
        return Err(PwError::UnknownNode(stream_node));
    }
    let borrow = proxies.borrow();
    let Some((meta, _)) = borrow.default_metadata.as_ref() else {
        return Err(PwError::Backend(
            "PipeWire default metadata object not available".to_owned(),
        ));
    };
    meta.set_property(
        stream_node.0,
        TARGET_OBJECT_METADATA_KEY,
        target_object.map(|_| "Spa:String"),
        target_object,
    );
    if let Ok(mut guard) = graph.write()
        && let Some(node) = guard.nodes.iter_mut().find(|n| n.id == stream_node)
    {
        node.target_object = target_object.map(ToOwned::to_owned);
    }
    Ok(())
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

fn set_live_node_volume(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    node_id: NodeId,
    gain_db: Option<f32>,
    muted: Option<bool>,
    reply: mpsc::Sender<Result<()>>,
) {
    let channels = graph.read().ok().map_or(2, |guard| {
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
    });

    let pod_bytes = match build_volume_pod(gain_db, muted, channels) {
        Ok(bytes) => bytes,
        Err(err) => {
            drop(reply.send(Err(err)));
            return;
        }
    };
    let Some(pod) = Pod::from_bytes(&pod_bytes) else {
        drop(reply.send(Err(PwError::Backend(
            "failed to construct SPA Props Pod for volume update".to_owned(),
        ))));
        return;
    };

    {
        let state = proxies.borrow();
        let Some(bound) = state.bound_nodes.get(&node_id) else {
            drop(reply.send(Err(PwError::UnknownNode(node_id))));
            return;
        };
        bound.node.set_param(ParamType::Props, 0, pod);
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
