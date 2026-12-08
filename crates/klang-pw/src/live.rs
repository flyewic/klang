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
use std::rc::Rc;
use std::sync::{Arc, RwLock, mpsc};
use std::thread::{self, JoinHandle};

use pipewire as pw;
use pw::context::ContextRc;
use pw::core::CoreRc;
use pw::link::Link;
use pw::main_loop::MainLoopRc;
use pw::metadata::Metadata;
use pw::node::Node;
use pw::properties::properties;
use pw::proxy::ProxyT as _;
use pw::types::ObjectType;
use tracing::{debug, info, warn};

use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, MediaClass, NodeId, PortDirection, PortId, PwLink, PwNode, PwPort,
    VirtualNodeKind, VirtualNodeSpec,
};
use crate::{MANAGED_PROPERTY, PipeWireBackend, TARGET_OBJECT_METADATA_KEY};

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
                run_pw_thread(pw_rx, &graph_bg, &ready_tx);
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
        self.send_cmd(|reply| PwCommand::LinkPorts {
            output_node,
            input_node,
            pairs,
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
        let node_name = snap
            .node(node_id)
            .ok_or(PwError::UnknownNode(node_id))?
            .name
            .clone();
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
        let mut guard = self
            .graph
            .write()
            .map_err(|_err| PwError::Backend("PipeWire graph lock poisoned".to_owned()))?;
        let node = guard
            .nodes
            .iter_mut()
            .find(|n| n.id == node_id)
            .ok_or(PwError::UnknownNode(node_id))?;
        if let Some(db) = gain_db {
            node.gain_db = db;
        }
        if let Some(m) = muted {
            node.muted = m;
        }
        Ok(())
    }
}

struct LiveProxies {
    nodes: HashMap<NodeId, Node>,
    links: HashMap<LinkId, Link>,
    default_metadata: Option<Metadata>,
}

#[expect(
    clippy::too_many_lines,
    reason = "PipeWire MainLoop setup and registry listener wiring"
)]
fn run_pw_thread(
    pw_rx: pw::channel::Receiver<PwCommand>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    ready_tx: &mpsc::Sender<Result<()>>,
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

    let proxies = Rc::new(RefCell::new(LiveProxies {
        nodes: HashMap::new(),
        links: HashMap::new(),
        default_metadata: None,
    }));

    let graph_add = Arc::clone(graph);
    let graph_rem = Arc::clone(graph);
    let proxies_reg = Rc::clone(&proxies);
    let registry_bind = registry.clone();

    let _reg_listener = registry
        .add_listener_local()
        .global(move |global| {
            let Some(props) = global.props else {
                return;
            };
            match global.type_ {
                ObjectType::Metadata => {
                    if props.get("metadata.name") == Some("default")
                        && let Ok(meta) = registry_bind.bind::<Metadata, _>(global)
                    {
                        debug!(id = global.id, "bound PipeWire default metadata");
                        proxies_reg.borrow_mut().default_metadata = Some(meta);
                    }
                }
                ObjectType::Node => {
                    if let Some(node) = parse_node(global.id, props)
                        && let Ok(mut guard) = graph_add.write()
                    {
                        guard.nodes.retain(|n| n.id != node.id);
                        guard.nodes.push(node);
                    }
                }
                ObjectType::Port => {
                    if let Some(port) = parse_port(global.id, props)
                        && let Ok(mut guard) = graph_add.write()
                    {
                        guard.ports.retain(|p| p.id != port.id);
                        guard.ports.push(port);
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
            if let Ok(mut guard) = graph_rem.write() {
                guard.nodes.retain(|n| n.id.0 != id);
                guard.ports.retain(|p| p.id.0 != id && p.node_id.0 != id);
                guard
                    .links
                    .retain(|l| l.id.0 != id && l.output_node.0 != id && l.input_node.0 != id);
            }
        })
        .register();

    let mainloop_cmd = mainloop.clone();
    let proxies_cmd = Rc::clone(&proxies);
    let graph_cmd = Arc::clone(graph);

    let _cmd_source = pw_rx.attach(mainloop.loop_(), move |cmd| {
        handle_pw_command(cmd, &mainloop_cmd, &core, &proxies_cmd, &graph_cmd);
    });

    info!("connected to live PipeWire daemon");
    drop(ready_tx.send(Ok(())));
    mainloop.run();
}

fn handle_pw_command(
    cmd: PwCommand,
    mainloop: &MainLoopRc,
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
) {
    match cmd {
        PwCommand::CreateVirtualNode { spec, reply } => {
            let res = create_live_virtual_node(core, proxies, &spec);
            drop(reply.send(res));
        }
        PwCommand::DestroyVirtualNode { id, reply } => {
            let res = if proxies.borrow_mut().nodes.remove(&id).is_some() {
                Ok(())
            } else {
                Err(PwError::NotKlangManaged(id))
            };
            drop(reply.send(res));
        }
        PwCommand::LinkPorts {
            output_node,
            input_node,
            pairs,
            reply,
        } => {
            let res = create_live_links(core, proxies, output_node, input_node, &pairs);
            drop(reply.send(res));
        }
        PwCommand::DestroyLink { id, reply } => {
            proxies.borrow_mut().links.remove(&id);
            if let Ok(mut guard) = graph.write() {
                guard.links.retain(|l| l.id != id);
            }
            drop(reply.send(Ok(())));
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
        PwCommand::Shutdown => {
            proxies.borrow_mut().links.clear();
            proxies.borrow_mut().nodes.clear();
            mainloop.quit();
        }
    }
}

fn create_live_virtual_node(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    spec: &VirtualNodeSpec,
) -> Result<NodeId> {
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

    let node = core
        .create_object::<Node>("adapter", &props)
        .map_err(|err| PwError::Backend(format!("create_object adapter failed: {err}")))?;
    let id = NodeId(node.upcast_ref().id());
    proxies.borrow_mut().nodes.insert(id, node);
    Ok(id)
}

fn create_live_links(
    core: &CoreRc,
    proxies: &Rc<RefCell<LiveProxies>>,
    output_node: NodeId,
    input_node: NodeId,
    pairs: &[(PortId, PortId)],
) -> Result<Vec<LinkId>> {
    let out_node_str = output_node.0.to_string();
    let in_node_str = input_node.0.to_string();
    let mut created = Vec::with_capacity(pairs.len());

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
        let link = core
            .create_object::<Link>("link-factory", &props)
            .map_err(|err| PwError::Backend(format!("create_object link-factory failed: {err}")))?;
        let link_id = LinkId(link.upcast_ref().id());
        proxies.borrow_mut().links.insert(link_id, link);
        created.push(link_id);
    }
    Ok(created)
}

fn set_live_target_object(
    proxies: &Rc<RefCell<LiveProxies>>,
    graph: &Arc<RwLock<GraphSnapshot>>,
    stream_node: NodeId,
    target_object: Option<&str>,
) -> Result<()> {
    let borrow = proxies.borrow();
    let Some(meta) = borrow.default_metadata.as_ref() else {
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
    let Some(meta) = borrow.default_metadata.as_ref() else {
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

fn parse_node(id: u32, props: &pw::spa::utils::dict::DictRef) -> Option<PwNode> {
    let raw_class = props.get("media.class")?;
    let klang_managed = props.get(MANAGED_PROPERTY) == Some("true");
    let media_class = match raw_class {
        "Audio/Sink" if klang_managed => MediaClass::VirtualSink,
        "Audio/Sink" => MediaClass::AudioSink,
        "Audio/Source/Virtual" => MediaClass::VirtualSource,
        "Audio/Source" => MediaClass::AudioSource,
        "Stream/Output/Audio" => MediaClass::StreamOutputAudio,
        "Stream/Input/Audio" => MediaClass::StreamInputAudio,
        _ => return None,
    };

    let name = props
        .get("node.name")
        .map_or_else(|| format!("node-{id}"), ToOwned::to_owned);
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
