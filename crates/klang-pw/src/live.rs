//! Live PipeWire backend running on a dedicated `MainLoop` thread (`pipewire-rs`).
//!
//! All `pipewire-rs` FFI proxies stay confined to the PipeWire thread. Callers interact
//! safely via a `pipewire::channel` command queue and a shared [`GraphSnapshot`] lock.
//!
//! WirePlumber coexistence:
//! - Virtual nodes are created with `klang.managed = "true"` and `node.passive = "true"`.
//! - App routing writes `target.object` on PipeWire's `default` [`Metadata`] object so
//!   WirePlumber honors Klang's routing instead of re-linking streams behind our back.
//! - Default sink/source selection writes `default.configured.audio.sink` /
//!   `default.configured.audio.source` on the `default` [`Metadata`] object.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::{Arc, RwLock, mpsc};
use std::thread::{self, JoinHandle};

use pipewire as pw;
use pw::context::ContextRc;
use pw::core::{CoreRc, PW_ID_CORE};
use pw::link::Link;
use pw::main_loop::MainLoopRc;
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node, NodeListener};
use pw::properties::properties;
use pw::proxy::{ProxyListener, ProxyT as _};
use pw::registry::RegistryRc;
use pw::spa::param::ParamType;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, Value, ValueArray};
use pw::spa::utils::SpaTypes;
use pw::spa::utils::result::AsyncSeq;
use pw::types::ObjectType;
use tracing::{debug, info, warn};

use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, MediaClass, NodeId, PortDirection, PortId, PwLink, PwNode, PwPort,
    VirtualNodeKind, VirtualNodeSpec,
};
use crate::{MANAGED_PROPERTY, PipeWireBackend, TARGET_OBJECT_METADATA_KEY};

/// Floor in dB used when converting a silent linear gain (`<= 0.0`) back to dB.
const MIN_GAIN_DB: f32 = -120.0;

/// Hard ceiling in dB applied to PipeWire node volume updates.
const MAX_GAIN_DB: f32 = 18.0;

enum PwCommand {
    CreateVirtualNode {
        spec: VirtualNodeSpec,
        reply: mpsc::Sender<Result<NodeId>>,
    },
    DestroyVirtualNode {
        id: NodeId,
        reply: mpsc::Sender<Result<()>>,
    },
    LinkPorts {
        output_node: NodeId,
        input_node: NodeId,
        existing_ids: Vec<LinkId>,
        pairs: Vec<(PortId, PortId)>,
        reply: mpsc::Sender<Result<Vec<LinkId>>>,
    },
    DestroyLink {
        id: LinkId,
        reply: mpsc::Sender<Result<()>>,
    },
    SetTargetObject {
        stream_node: NodeId,
        target_object: Option<String>,
        reply: mpsc::Sender<Result<()>>,
    },
    SetDefaultNode {
        kind: VirtualNodeKind,
        node_name: String,
        reply: mpsc::Sender<Result<()>>,
    },
    SetNodeVolume {
        node_id: NodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
        reply: mpsc::Sender<Result<()>>,
    },
    Shutdown,
}

/// Live connection to a running PipeWire daemon.
pub struct LivePipeWire {
    tx: pw::channel::Sender<PwCommand>,
    graph: Arc<RwLock<GraphSnapshot>>,
    thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for LivePipeWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LivePipeWire")
            .field("active", &self.thread.is_some())
            .finish_non_exhaustive()
    }
}

impl LivePipeWire {
    /// Spawns a dedicated PipeWire main-loop thread and connects to the local PipeWire daemon.
    ///
    /// Waits for an initial registry sync before returning so `snapshot()` immediately reflects
    /// existing nodes, ports, links, clock format, and metadata.
    ///
    /// # Errors
    /// Returns [`PwError::Backend`] if PipeWire is unavailable or connection fails.
    pub fn connect() -> Result<Self> {
        let graph = Arc::new(RwLock::new(GraphSnapshot {
            sample_rate: 48_000,
            quantum: 256,
            default_sink: None,
            default_source: None,
            nodes: Vec::new(),
            ports: Vec::new(),
            links: Vec::new(),
        }));
        let (pw_tx, pw_rx) = pw::channel::channel::<PwCommand>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let graph_bg = Arc::clone(&graph);

        let thread = thread::Builder::new()
            .name("klang-pw".to_owned())
            .spawn(move || {
                run_pw_thread(pw_rx, &graph_bg, ready_tx);
            })
            .map_err(|err| PwError::Backend(err.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: pw_tx,
                graph,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                drop(thread.join());
                Err(err)
            }
            Err(_) => {
                drop(thread.join());
                Err(PwError::Backend(
                    "PipeWire thread exited before ready".to_owned(),
                ))
            }
        }
    }

    fn send_cmd<T>(&self, build: impl FnOnce(mpsc::Sender<Result<T>>) -> PwCommand) -> Result<T> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(build(reply))
            .map_err(|_err| PwError::Backend("PipeWire thread disconnected".to_owned()))?;
        rx.recv()
            .map_err(|_err| PwError::Backend("PipeWire thread dropped reply".to_owned()))?
    }
}

impl Drop for LivePipeWire {
    fn drop(&mut self) {
        if self.tx.send(PwCommand::Shutdown).is_err() {
            debug!("PipeWire main loop already exited");
        }
        if let Some(handle) = self.thread.take()
            && let Err(err) = handle.join()
        {
            warn!(?err, "PipeWire background thread panicked on shutdown");
        }
    }
}

impl PipeWireBackend for LivePipeWire {
    fn is_live(&self) -> bool {
        true
    }

    fn snapshot(&self) -> Result<GraphSnapshot> {
        self.graph
            .read()
            .map(|guard| guard.clone())
            .map_err(|_err| PwError::Backend("PipeWire graph lock poisoned".to_owned()))
    }

    fn create_virtual_node(&mut self, spec: &VirtualNodeSpec) -> Result<NodeId> {
        if spec.node_name.trim().is_empty() {
            return Err(PwError::InvalidSpec(
                "node_name must not be empty".to_owned(),
            ));
        }
        if spec.channels == 0 || spec.channels > 2 {
            return Err(PwError::InvalidSpec(format!(
                "unsupported channel count {}; expected 1 or 2",
                spec.channels
            )));
        }
        let spec_owned = spec.clone();
        self.send_cmd(|reply| PwCommand::CreateVirtualNode {
            spec: spec_owned,
            reply,
        })
    }

    fn destroy_virtual_node(&mut self, id: NodeId) -> Result<()> {
        self.send_cmd(|reply| PwCommand::DestroyVirtualNode { id, reply })
    }

    fn link_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<Vec<LinkId>> {
        let snap = self.snapshot()?;
        if snap.node(output_node).is_none() {
            return Err(PwError::UnknownNode(output_node));
        }
        if snap.node(input_node).is_none() {
            return Err(PwError::UnknownNode(input_node));
        }
        let pairs = snap.match_port_pairs(output_node, input_node);
        if pairs.is_empty() {
            return Err(PwError::IncompatiblePorts {
                output: output_node,
                input: input_node,
            });
        }
        let mut existing_ids = Vec::new();
        let mut missing_pairs = Vec::new();
        for (output_port, input_port) in pairs {
            if let Some(existing) = snap
                .links
                .iter()
                .find(|l| l.output_port == output_port && l.input_port == input_port)
            {
                existing_ids.push(existing.id);
            } else {
                missing_pairs.push((output_port, input_port));
            }
        }
        if missing_pairs.is_empty() {
            return Ok(existing_ids);
        }
        self.send_cmd(|reply| PwCommand::LinkPorts {
            output_node,
            input_node,
            existing_ids,
            pairs: missing_pairs,
            reply,
        })
    }

    fn unlink_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<()> {
        let snap = self.snapshot()?;
        let matching: Vec<LinkId> = snap
            .links
            .iter()
            .filter(|l| l.output_node == output_node && l.input_node == input_node)
            .map(|l| l.id)
            .collect();
        for link_id in matching {
            self.destroy_link(link_id)?;
        }
        Ok(())
    }

    fn destroy_link(&mut self, id: LinkId) -> Result<()> {
        self.send_cmd(|reply| PwCommand::DestroyLink { id, reply })
    }

    fn set_stream_target_object(
        &mut self,
        stream_node: NodeId,
        target_object: Option<&str>,
    ) -> Result<()> {
        let target_owned = target_object.map(ToOwned::to_owned);
        self.send_cmd(|reply| PwCommand::SetTargetObject {
            stream_node,
            target_object: target_owned,
            reply,
        })
    }

    fn set_default_node(&mut self, kind: VirtualNodeKind, node_id: NodeId) -> Result<()> {
        let snap = self.snapshot()?;
        let node = snap.node(node_id).ok_or(PwError::UnknownNode(node_id))?;
        if !kind.matches_media_class(node.media_class) {
            return Err(PwError::InvalidSpec(format!(
                "node {node_id} with media class {:?} cannot be set as default {kind:?}",
                node.media_class
            )));
        }
        let node_name = node.name.clone();
        self.send_cmd(|reply| PwCommand::SetDefaultNode {
            kind,
            node_name,
            reply,
        })
    }

    fn set_node_volume(
        &mut self,
        node_id: NodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
    ) -> Result<()> {
        if let Some(db) = gain_db
            && !db.is_finite()
        {
            return Err(PwError::InvalidSpec("gain_db must be finite".to_owned()));
        }
        self.send_cmd(|reply| PwCommand::SetNodeVolume {
            node_id,
            gain_db,
            muted,
            reply,
        })
    }
}

struct BoundNode {
    node: Node,
    _listener: NodeListener,
}

struct ManagedNode {
    _node: Node,
    _listener: ProxyListener,
}

struct PendingVirtualNode {
    node: Node,
    listener: ProxyListener,
    expected_ports: usize,
    reply: Option<mpsc::Sender<Result<NodeId>>>,
}

struct AwaitingNode {
    global_id: NodeId,
    expected_ports: usize,
    sync_seq: Option<AsyncSeq>,
    synced: bool,
    reply: mpsc::Sender<Result<NodeId>>,
}

struct ManagedLink {
    _link: Link,
    _listener: ProxyListener,
}

struct PendingLinkBatch {
    sync_seq: AsyncSeq,
    existing_ids: Vec<LinkId>,
    proxy_ids: Vec<u32>,
    resolved_ids: HashMap<u32, LinkId>,
    error: Option<String>,
    reply: mpsc::Sender<Result<Vec<LinkId>>>,
}

#[derive(Default)]
struct MetadataState {
    target_objects: HashMap<u32, String>,
    default_sink_name: Option<String>,
    configured_sink_name: Option<String>,
    default_source_name: Option<String>,
    configured_source_name: Option<String>,
}

impl MetadataState {
    fn resolve_defaults(&self, guard: &mut GraphSnapshot) {
        let sink_name = self
            .default_sink_name
            .as_deref()
            .or(self.configured_sink_name.as_deref());
        guard.default_sink = sink_name.and_then(|name| guard.node_by_name(name).map(|n| n.id));

        let source_name = self
            .default_source_name
            .as_deref()
            .or(self.configured_source_name.as_deref());
        guard.default_source = source_name.and_then(|name| guard.node_by_name(name).map(|n| n.id));
    }
}

struct LiveProxies {
    managed_nodes: HashMap<NodeId, ManagedNode>,
    pending_nodes: HashMap<u32, PendingVirtualNode>,
    awaiting_nodes: Vec<AwaitingNode>,
    bound_nodes: HashMap<NodeId, BoundNode>,
    links: HashMap<LinkId, ManagedLink>,
    pending_links: HashMap<u32, ManagedLink>,
    pending_link_batches: Vec<PendingLinkBatch>,
    default_metadata: Option<(Metadata, MetadataListener)>,
    settings_metadata: Option<(Metadata, MetadataListener)>,
    metadata_state: MetadataState,
    ready_tx: Option<mpsc::Sender<Result<()>>>,
    ready_seq: Option<AsyncSeq>,
    pending_syncs: Vec<(AsyncSeq, mpsc::Sender<Result<()>>)>,
}

impl LiveProxies {
    fn new(ready_tx: mpsc::Sender<Result<()>>) -> Self {
        Self {
            managed_nodes: HashMap::new(),
            pending_nodes: HashMap::new(),
            awaiting_nodes: Vec::new(),
            bound_nodes: HashMap::new(),
            links: HashMap::new(),
            pending_links: HashMap::new(),
            pending_link_batches: Vec::new(),
            default_metadata: None,
            settings_metadata: None,
            metadata_state: MetadataState::default(),
            ready_tx: Some(ready_tx),
            ready_seq: None,
            pending_syncs: Vec::new(),
        }
    }

    fn clear_all(&mut self) {
        self.pending_syncs.clear();
        self.pending_link_batches.clear();
        self.pending_links.clear();
        self.links.clear();
        self.awaiting_nodes.clear();
        self.pending_nodes.clear();
        self.managed_nodes.clear();
        self.bound_nodes.clear();
        self.default_metadata = None;
        self.settings_metadata = None;
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "PipeWire MainLoop setup, core sync, and registry listener wiring"
)]
fn run_pw_thread(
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
            let Some(props) = global.props else {
                return;
            };
            match global.type_ {
                ObjectType::Metadata => match props.get("metadata.name") {
                    Some("default") => {
                        bind_default_metadata(
                            &registry_bind,
                            &core_reg,
                            global,
                            &proxies_reg,
                            &graph_add,
                        );
                    }
                    Some("settings") => {
                        bind_settings_metadata(
                            &registry_bind,
                            &core_reg,
                            global,
                            &proxies_reg,
                            &graph_add,
                        );
                    }
                    _ => {}
                },
                ObjectType::Node => {
                    if let Some(mut node) = parse_node(global.id, props) {
                        {
                            let state = &proxies_reg.borrow().metadata_state;
                            if let Some(target) = state.target_objects.get(&global.id) {
                                node.target_object = Some(target.clone());
                            }
                        }
                        if let Ok(mut guard) = graph_add.write() {
                            if let Some(prev) = guard.nodes.iter().find(|n| n.id == node.id) {
                                node.gain_db = prev.gain_db;
                                node.muted = prev.muted;
                            }
                            guard.nodes.retain(|n| n.id != node.id);
                            guard.nodes.push(node);
                            proxies_reg
                                .borrow()
                                .metadata_state
                                .resolve_defaults(&mut guard);
                        }
                        bind_audio_node(&registry_bind, global, &proxies_reg, &graph_add);
                        try_complete_awaiting_nodes(&proxies_reg, &graph_add, None);
                    }
                }
                ObjectType::Port => {
                    if let Some(port) = parse_port(global.id, props) {
                        if let Ok(mut guard) = graph_add.write() {
                            guard.ports.retain(|p| p.id != port.id);
                            guard.ports.push(port);
                        }
                        try_complete_awaiting_nodes(&proxies_reg, &graph_add, None);
                    }
                }
                ObjectType::Link => {
                    if let Some(link) = parse_link(global.id, props)
                        && let Ok(mut guard) = graph_add.write()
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
        })
        .global_remove(move |id| {
            {
                let mut state = proxies_remove.borrow_mut();
                state.managed_nodes.remove(&NodeId(id));
                state.bound_nodes.remove(&NodeId(id));
                state.links.remove(&LinkId(id));
                state.metadata_state.target_objects.remove(&id);
            }
            if let Ok(mut guard) = graph_rem.write() {
                guard.nodes.retain(|n| n.id.0 != id);
                guard.ports.retain(|p| p.id.0 != id && p.node_id.0 != id);
                guard
                    .links
                    .retain(|l| l.id.0 != id && l.output_node.0 != id && l.input_node.0 != id);
                proxies_remove
                    .borrow()
                    .metadata_state
                    .resolve_defaults(&mut guard);
            }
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

    let completed_syncs: Vec<mpsc::Sender<Result<()>>> = {
        let mut state = proxies.borrow_mut();
        let mut done = Vec::new();
        let mut idx = 0;
        while idx < state.pending_syncs.len() {
            if state.pending_syncs.get(idx).is_some_and(|(s, _)| *s == seq) {
                done.push(state.pending_syncs.remove(idx).1);
            } else {
                idx += 1;
            }
        }
        done
    };
    for reply in completed_syncs {
        drop(reply.send(Ok(())));
    }

    let completed_batches: Vec<PendingLinkBatch> = {
        let mut state = proxies.borrow_mut();
        let mut done = Vec::new();
        let mut idx = 0;
        while idx < state.pending_link_batches.len() {
            if state
                .pending_link_batches
                .get(idx)
                .is_some_and(|b| b.sync_seq == seq)
            {
                done.push(state.pending_link_batches.remove(idx));
            } else {
                idx += 1;
            }
        }
        done
    };
    for batch in completed_batches {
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
}

fn try_complete_awaiting_nodes(
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    completed_seq: Option<AsyncSeq>,
) {
    let Ok(guard) = graph.read() else {
        return;
    };
    let mut ready_replies: Vec<(mpsc::Sender<Result<NodeId>>, NodeId)> = Vec::new();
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
            let is_ready = state.awaiting_nodes.get(idx).is_some_and(|awaiting| {
                if guard.node(awaiting.global_id).is_none() {
                    return false;
                }
                let port_count = guard
                    .ports
                    .iter()
                    .filter(|p| p.node_id == awaiting.global_id)
                    .count();
                port_count >= awaiting.expected_ports || awaiting.synced
            });
            if is_ready {
                let item = state.awaiting_nodes.remove(idx);
                ready_replies.push((item.reply, item.global_id));
            } else {
                idx += 1;
            }
        }
    }
    drop(guard);
    for (reply, global_id) in ready_replies {
        drop(reply.send(Ok(global_id)));
    }
}

fn bind_default_metadata(
    registry: &RegistryRc,
    core: &CoreRc,
    global: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>,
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
                Some("default.audio.sink") if subject == 0 => {
                    state.metadata_state.default_sink_name =
                        value.and_then(parse_default_node_name);
                    if let Ok(mut guard) = graph_meta.write() {
                        state.metadata_state.resolve_defaults(&mut guard);
                    }
                }
                Some("default.configured.audio.sink") if subject == 0 => {
                    state.metadata_state.configured_sink_name =
                        value.and_then(parse_default_node_name);
                    if let Ok(mut guard) = graph_meta.write() {
                        state.metadata_state.resolve_defaults(&mut guard);
                    }
                }
                Some("default.audio.source") if subject == 0 => {
                    state.metadata_state.default_source_name =
                        value.and_then(parse_default_node_name);
                    if let Ok(mut guard) = graph_meta.write() {
                        state.metadata_state.resolve_defaults(&mut guard);
                    }
                }
                Some("default.configured.audio.source") if subject == 0 => {
                    state.metadata_state.configured_source_name =
                        value.and_then(parse_default_node_name);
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

fn bind_settings_metadata(
    registry: &RegistryRc,
    core: &CoreRc,
    global: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>,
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

fn bind_audio_node(
    registry: &RegistryRc,
    global: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>,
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
    let graph_param = Arc::clone(graph);
    let listener = node
        .add_listener_local()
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

fn handle_pw_command(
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
    let escaped = node_name.replace('\\', "\\\\").replace('"', "\\\"");
    let json = format!("{{\"name\":\"{escaped}\"}}");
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

fn db_to_linear(gain_db: f32) -> f32 {
    if gain_db <= MIN_GAIN_DB {
        0.0
    } else {
        10.0_f32.powf(gain_db.min(MAX_GAIN_DB) / 20.0)
    }
}

fn linear_to_db(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 0.0 {
        MIN_GAIN_DB
    } else {
        (20.0 * linear.log10()).max(MIN_GAIN_DB)
    }
}

fn build_volume_pod(gain_db: Option<f32>, muted: Option<bool>, channels: usize) -> Result<Vec<u8>> {
    let mut properties = Vec::new();
    if let Some(m) = muted {
        properties.push(Property::new(pw::spa::sys::SPA_PROP_mute, Value::Bool(m)));
    }
    if let Some(db) = gain_db {
        let linear = db_to_linear(db);
        properties.push(Property::new(
            pw::spa::sys::SPA_PROP_volume,
            Value::Float(linear),
        ));
        properties.push(Property::new(
            pw::spa::sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(vec![linear; channels.max(1)])),
        ));
    }
    let obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties,
    };
    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|err| PwError::Backend(format!("failed to serialize SPA Props Pod: {err}")))?;
    Ok(cursor.into_inner())
}

fn parse_props_pod(pod: &Pod) -> (Option<f32>, Option<bool>) {
    let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return (None, None);
    };
    let mut gain_db = None;
    let mut muted = None;
    for prop in obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PROP_mute => {
                if let Value::Bool(m) = prop.value {
                    muted = Some(m);
                }
            }
            pw::spa::sys::SPA_PROP_channelVolumes => {
                if let Value::ValueArray(ValueArray::Float(vols)) = prop.value
                    && let Some(&first) = vols.first()
                {
                    gain_db = Some(linear_to_db(first));
                }
            }
            pw::spa::sys::SPA_PROP_volume if gain_db.is_none() => {
                if let Value::Float(vol) = prop.value {
                    gain_db = Some(linear_to_db(vol));
                }
            }
            _ => {}
        }
    }
    (gain_db, muted)
}

fn parse_nonzero_u32(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|&v| v > 0)
}

/// Extracts the `"name"` string value from PipeWire's default node metadata JSON
/// (e.g. `{"name":"alsa_output.usb-headphones"}`).
fn parse_default_node_name(json: &str) -> Option<String> {
    let key_pos = json.find("\"name\"")?;
    let after_key = json.get(key_pos + "\"name\"".len()..)?;
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key.get(colon_pos + 1..)?.trim_start();
    let rest = after_colon.strip_prefix('"')?;

    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return (!out.is_empty()).then_some(out),
            '\\' => {
                let escaped = chars.next()?;
                out.push(escaped);
            }
            other => out.push(other),
        }
    }
    None
}

fn is_klang_managed_node(name: &str, managed_prop: Option<&str>) -> bool {
    managed_prop.map_or_else(
        || name.starts_with("klang.sink.") || name.starts_with("klang.source."),
        |v| v == "true",
    )
}

fn parse_node(id: u32, props: &pw::spa::utils::dict::DictRef) -> Option<PwNode> {
    let raw_class = props.get("media.class")?;
    let name = props
        .get("node.name")
        .map_or_else(|| format!("node-{id}"), ToOwned::to_owned);
    // PipeWire's registry `global` event only forwards a standard subset of node properties
    // and omits custom keys like `klang.managed`, so fall back to Klang's deterministic
    // `klang.sink.*` / `klang.source.*` naming prefix as well.
    let klang_managed = is_klang_managed_node(&name, props.get(MANAGED_PROPERTY));
    let media_class = match raw_class {
        "Audio/Sink" if klang_managed => MediaClass::VirtualSink,
        "Audio/Sink" => MediaClass::AudioSink,
        "Audio/Source/Virtual" => MediaClass::VirtualSource,
        "Audio/Source" => MediaClass::AudioSource,
        "Stream/Output/Audio" => MediaClass::StreamOutputAudio,
        "Stream/Input/Audio" => MediaClass::StreamInputAudio,
        _ => return None,
    };

    let description = props
        .get("node.description")
        .or_else(|| props.get("node.nick"))
        .or_else(|| props.get("application.name"))
        .map_or_else(|| name.clone(), ToOwned::to_owned);

    Some(PwNode {
        id: NodeId(id),
        name,
        description,
        media_class,
        klang_managed,
        passive: props.get("node.passive") == Some("true"),
        application_name: props.get("application.name").map(ToOwned::to_owned),
        binary: props
            .get("application.process.binary")
            .map(ToOwned::to_owned),
        media_role: props.get("media.role").map(ToOwned::to_owned),
        target_object: props.get(TARGET_OBJECT_METADATA_KEY).map(ToOwned::to_owned),
        gain_db: 0.0,
        muted: false,
    })
}

fn parse_port(id: u32, props: &pw::spa::utils::dict::DictRef) -> Option<PwPort> {
    let node_id: u32 = props.get("node.id")?.parse().ok()?;
    let direction = match props.get("port.direction")? {
        "in" => PortDirection::Input,
        "out" => PortDirection::Output,
        _ => return None,
    };
    let name = props
        .get("port.name")
        .map_or_else(|| format!("port-{id}"), ToOwned::to_owned);
    let channel = props.get("audio.channel").map(ToOwned::to_owned);
    Some(PwPort {
        id: PortId(id),
        node_id: NodeId(node_id),
        name,
        direction,
        channel,
    })
}

fn parse_link(id: u32, props: &pw::spa::utils::dict::DictRef) -> Option<PwLink> {
    let output_node: u32 = props.get("link.output.node")?.parse().ok()?;
    let output_port: u32 = props.get("link.output.port")?.parse().ok()?;
    let input_node: u32 = props.get("link.input.node")?.parse().ok()?;
    let input_port: u32 = props.get("link.input.port")?.parse().ok()?;
    Some(PwLink {
        id: LinkId(id),
        output_node: NodeId(output_node),
        output_port: PortId(output_port),
        input_node: NodeId(input_node),
        input_port: PortId(input_port),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_node_name_handles_plain_and_escaped_json() {
        assert_eq!(
            parse_default_node_name(r#"{"name":"alsa_output.usb-headphones"}"#).as_deref(),
            Some("alsa_output.usb-headphones")
        );
        assert_eq!(
            parse_default_node_name(r#"{ "name" : "klang.sink.\"comms\"" }"#).as_deref(),
            Some(r#"klang.sink."comms""#)
        );
        assert_eq!(parse_default_node_name(r#"{"name":""}"#), None);
        assert_eq!(parse_default_node_name("{}"), None);
    }

    #[test]
    fn volume_pod_roundtrips_gain_and_mute() {
        let bytes = build_volume_pod(Some(-6.0), Some(true), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (gain_db, muted) = parse_props_pod(pod);
        assert_eq!(muted, Some(true));
        let db = gain_db.unwrap();
        assert!((db - (-6.0)).abs() < 0.01, "expected ~-6.0 dB, got {db}");
    }

    #[test]
    fn volume_pod_handles_mute_only_update() {
        let bytes = build_volume_pod(None, Some(false), 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (gain_db, muted) = parse_props_pod(pod);
        assert_eq!(gain_db, None);
        assert_eq!(muted, Some(false));
    }

    #[test]
    fn volume_pod_clamps_gain_to_max_ceiling() {
        let bytes = build_volume_pod(Some(1_000.0), None, 2).unwrap();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (gain_db, muted) = parse_props_pod(pod);
        assert_eq!(muted, None);
        let db = gain_db.unwrap();
        assert!(db.is_finite());
        assert!(
            (db - MAX_GAIN_DB).abs() < 0.01,
            "expected ~{MAX_GAIN_DB} dB, got {db}"
        );
    }

    #[test]
    fn parse_nonzero_u32_rejects_zero_and_invalid() {
        assert_eq!(parse_nonzero_u32("48000"), Some(48_000));
        assert_eq!(parse_nonzero_u32(" 128 "), Some(128));
        assert_eq!(parse_nonzero_u32("0"), None);
        assert_eq!(parse_nonzero_u32("abc"), None);
    }

    #[test]
    fn klang_managed_node_detected_by_property_or_prefix() {
        assert!(is_klang_managed_node("custom", Some("true")));
        assert!(is_klang_managed_node("klang.sink.comms", None));
        assert!(is_klang_managed_node("klang.source.mic", None));
        assert!(!is_klang_managed_node("klang.sink.comms", Some("false")));
        assert!(!is_klang_managed_node("alsa_output.pci-0000", None));
        assert!(!is_klang_managed_node("klang.other.foo", Some("false")));
    }
}
