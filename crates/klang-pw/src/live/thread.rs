//! PipeWire `MainLoop` thread, registry event handlers, and core sync completion.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock, mpsc};

use pipewire as pw;
use pw::context::ContextRc;
use pw::core::{CoreRc, PW_ID_CORE};
use pw::main_loop::MainLoopRc;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa::utils::dict::DictRef;
use pw::spa::utils::result::AsyncSeq;
use pw::types::ObjectType;
use tracing::{info, warn};

use super::PwCommand;
use super::bindings::{bind_audio_node, bind_default_metadata, bind_settings_metadata};
use super::commands::{ensure_insert_links, handle_pw_command};
use super::parse::{parse_link, parse_node, parse_nonzero_u32, parse_port};
use super::state::{LiveProxies, PendingLinkBatch};
use crate::error::{PwError, Result};
use crate::model::{GraphSnapshot, LinkId, NodeId};

pub(super) fn run_pw_thread(
    pw_rx: pw::channel::Receiver<PwCommand>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    ready_tx: mpsc::Sender<Result<()>>,
) {
    pw::init();

    let Ok(mainloop) = MainLoopRc::new(None) else {
        drop(ready_tx.send(Err(PwError::Backend(
            "failed to create PipeWire MainLoop".to_owned(),
        ))));
        return;
    };
    let Ok(context) = ContextRc::new(&mainloop, None) else {
        drop(ready_tx.send(Err(PwError::Backend(
            "failed to create PipeWire Context".to_owned(),
        ))));
        return;
    };
    let Ok(core) = context.connect_rc(None) else {
        drop(ready_tx.send(Err(PwError::Backend(
            "failed to connect to PipeWire daemon".to_owned(),
        ))));
        return;
    };
    let Ok(registry) = core.get_registry_rc() else {
        drop(ready_tx.send(Err(PwError::Backend(
            "failed to acquire PipeWire Registry".to_owned(),
        ))));
        return;
    };

    let proxies = Rc::new(RefCell::new(LiveProxies::new(ready_tx)));

    let graph_core_info = Arc::clone(graph);
    let graph_core_done = Arc::clone(graph);
    let proxies_core_done = Rc::clone(&proxies);
    let proxies_core_err = Rc::clone(&proxies);

    let _core_listener = core
        .add_listener_local()
        .info(move |info| {
            let Some(props) = info.props() else {
                return;
            };
            if let Ok(mut guard) = graph_core_info.write() {
                if let Some(rate) = props.get("default.clock.rate").and_then(parse_nonzero_u32) {
                    guard.sample_rate = rate;
                }
                if let Some(quantum) = props
                    .get("default.clock.quantum")
                    .and_then(parse_nonzero_u32)
                {
                    guard.quantum = quantum;
                }
            }
        })
        .done(move |id, seq| {
            if id != PW_ID_CORE {
                return;
            }
            handle_core_done(seq, &proxies_core_done, &graph_core_done);
        })
        .error(move |id, seq, res, message| {
            warn!(id, seq, res, message, "PipeWire core error");
            if id == PW_ID_CORE {
                let err_msg = format!("PipeWire core error ({res}): {message}");
                proxies_core_err.borrow_mut().fail_all_pending(&err_msg);
            }
        })
        .register();

    let graph_add = Arc::clone(graph);
    let graph_rem = Arc::clone(graph);
    let proxies_reg = Rc::clone(&proxies);
    let proxies_remove = Rc::clone(&proxies);
    let registry_bind = registry.clone();
    let core_reg = core.clone();

    let _reg_listener = registry
        .add_listener_local()
        .global(move |global| {
            handle_global(global, &registry_bind, &core_reg, &proxies_reg, &graph_add);
        })
        .global_remove(move |id| {
            handle_global_remove(id, &proxies_remove, &graph_rem);
        })
        .register();

    if let Ok(seq) = core.sync(0) {
        proxies.borrow_mut().ready_seq = Some(seq);
    } else if let Some(tx) = proxies.borrow_mut().ready_tx.take() {
        drop(tx.send(Err(PwError::Backend(
            "failed to schedule initial PipeWire registry sync".to_owned(),
        ))));
        return;
    }

    let mainloop_cmd = mainloop.clone();
    let proxies_cmd = Rc::clone(&proxies);
    let graph_cmd = Arc::clone(graph);
    let registry_cmd = registry;

    let _cmd_source = pw_rx.attach(mainloop.loop_(), move |cmd| {
        handle_pw_command(
            cmd,
            &mainloop_cmd,
            &core,
            &registry_cmd,
            &proxies_cmd,
            &graph_cmd,
        );
    });

    mainloop.run();
}

fn handle_global(
    global: &GlobalObject<&DictRef>,
    registry: &RegistryRc,
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let Some(props) = global.props else {
        return;
    };
    match global.type_ {
        ObjectType::Metadata => match props.get("metadata.name") {
            Some("default") => bind_default_metadata(registry, core, global, proxies, graph),
            Some("settings") => bind_settings_metadata(registry, core, global, proxies, graph),
            _ => {}
        },
        ObjectType::Node => {
            if let Some(mut node) = parse_node(global.id, props) {
                {
                    let state = &proxies.borrow().metadata_state;
                    if let Some(target) = state.target_objects.get(&global.id) {
                        node.target_object = Some(target.clone());
                    }
                }
                if let Ok(mut guard) = graph.write() {
                    if let Some(prev) = guard.nodes.iter().find(|n| n.id == node.id) {
                        node.gain_db = prev.gain_db;
                        node.muted = prev.muted;
                    }
                    guard.nodes.retain(|n| n.id != node.id);
                    guard.nodes.push(node);
                    proxies.borrow().metadata_state.resolve_defaults(&mut guard);
                }
                bind_audio_node(registry, global, proxies, graph);
                try_complete_awaiting_nodes(proxies, graph, None);
            }
        }
        ObjectType::Port => {
            if let Some(port) = parse_port(global.id, props) {
                if let Ok(mut guard) = graph.write() {
                    guard.ports.retain(|p| p.id != port.id);
                    guard.ports.push(port);
                }
                ensure_insert_links(core, proxies, graph);
                try_complete_awaiting_nodes(proxies, graph, None);
            }
        }
        ObjectType::Link => {
            if let Some(link) = parse_link(global.id, props)
                && let Ok(mut guard) = graph.write()
            {
                guard.links.retain(|l| l.id != link.id);
                guard.links.push(link);
            }
        }
        ObjectType::Client
        | ObjectType::ClientEndpoint
        | ObjectType::ClientNode
        | ObjectType::ClientSession
        | ObjectType::Core
        | ObjectType::Device
        | ObjectType::Endpoint
        | ObjectType::EndpointLink
        | ObjectType::EndpointStream
        | ObjectType::Factory
        | ObjectType::Module
        | ObjectType::Profiler
        | ObjectType::Registry
        | ObjectType::Session
        | ObjectType::Other(_) => {}
    }
}

fn handle_global_remove(
    id: u32,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    // Dropped once the borrow ends, so destroying the filter never runs under it.
    let removed_filter;
    let removed_pending;
    {
        let mut state = proxies.borrow_mut();
        removed_filter = state.filters.remove(&NodeId(id));
        removed_pending = state.pending_filters.remove(&NodeId(id));
        state.insert_wiring.remove(&NodeId(id));
        for wiring in state.insert_wiring.values_mut() {
            wiring
                .links
                .retain(|&(out, input), _| out.0 != id && input.0 != id);
        }
        state.managed_nodes.remove(&NodeId(id));
        state.bound_nodes.remove(&NodeId(id));
        state.links.remove(&LinkId(id));
        state.metadata_state.target_objects.remove(&id);
    }
    if let Ok(mut guard) = graph.write() {
        guard.nodes.retain(|n| n.id.0 != id);
        guard.ports.retain(|p| p.id.0 != id && p.node_id.0 != id);
        guard
            .links
            .retain(|l| l.id.0 != id && l.output_node.0 != id && l.input_node.0 != id);
        proxies.borrow().metadata_state.resolve_defaults(&mut guard);
    }
    drop(removed_filter);
    drop(removed_pending);
}

fn handle_core_done(
    seq: AsyncSeq,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    let ready_tx = {
        let mut state = proxies.borrow_mut();
        if state.ready_seq == Some(seq) {
            state.ready_seq = None;
            state.ready_tx.take()
        } else {
            None
        }
    };
    if let Some(tx) = ready_tx {
        info!("connected to live PipeWire daemon");
        drop(tx.send(Ok(())));
    }

    try_complete_awaiting_nodes(proxies, graph, Some(seq));

    let completed_syncs =
        drain_matching(&mut proxies.borrow_mut().pending_syncs, |(s, _)| *s == seq);
    for (_, reply) in completed_syncs {
        drop(reply.send(Ok(())));
    }

    let completed_batches = drain_matching(&mut proxies.borrow_mut().pending_link_batches, |b| {
        b.sync_seq == seq
    });
    for batch in completed_batches {
        complete_link_batch(batch, proxies);
    }
}

fn drain_matching<T>(items: &mut Vec<T>, pred: impl Fn(&T) -> bool) -> Vec<T> {
    let mut matched = Vec::new();
    let mut idx = 0;
    while idx < items.len() {
        if items.get(idx).is_some_and(&pred) {
            matched.push(items.remove(idx));
        } else {
            idx += 1;
        }
    }
    matched
}

fn complete_link_batch(batch: PendingLinkBatch, proxies: &Rc<RefCell<LiveProxies>>) {
    let mut ids = batch.existing_ids;
    let mut unresolved = Vec::new();
    for proxy_id in &batch.proxy_ids {
        if let Some(&global_id) = batch.resolved_ids.get(proxy_id) {
            ids.push(global_id);
        } else {
            unresolved.push(*proxy_id);
        }
    }
    if unresolved.is_empty() && batch.error.is_none() {
        drop(batch.reply.send(Ok(ids)));
    } else {
        let mut state = proxies.borrow_mut();
        for proxy_id in &unresolved {
            state.pending_links.remove(proxy_id);
        }
        for global_id in batch.resolved_ids.values() {
            state.links.remove(global_id);
        }
        drop(state);
        let msg = batch.error.unwrap_or_else(|| {
            format!("PipeWire link creation failed for unbound proxies: {unresolved:?}")
        });
        drop(batch.reply.send(Err(PwError::Backend(msg))));
    }
}

pub(super) fn try_complete_awaiting_nodes(
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    completed_seq: Option<AsyncSeq>,
) {
    let Ok(guard) = graph.read() else {
        return;
    };
    let mut ready_replies: Vec<(mpsc::Sender<Result<NodeId>>, Result<NodeId>)> = Vec::new();
    {
        let mut state = proxies.borrow_mut();
        if let Some(seq) = completed_seq {
            for awaiting in &mut state.awaiting_nodes {
                if awaiting.sync_seq == Some(seq) {
                    awaiting.synced = true;
                }
            }
        }
        let mut idx = 0;
        while idx < state.awaiting_nodes.len() {
            let outcome = state.awaiting_nodes.get(idx).and_then(|awaiting| {
                if !awaiting.hidden && guard.node(awaiting.global_id).is_none() {
                    return awaiting.synced.then(|| {
                        Err(PwError::Backend(format!(
                            "virtual node {} did not appear in PipeWire registry before sync",
                            awaiting.global_id
                        )))
                    });
                }
                let port_count = guard
                    .ports
                    .iter()
                    .filter(|p| p.node_id == awaiting.global_id)
                    .count();
                (port_count >= awaiting.expected_ports || awaiting.synced)
                    .then_some(Ok(awaiting.global_id))
            });
            if let Some(result) = outcome {
                let item = state.awaiting_nodes.remove(idx);
                ready_replies.push((item.reply, result));
            } else {
                idx += 1;
            }
        }
    }
    drop(guard);
    for (reply, result) in ready_replies {
        drop(reply.send(result));
    }
}
