//! Deterministic in-memory PipeWire backend for headless unit and integration tests.

use crate::PipeWireBackend;
use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, MediaClass, NodeId, PortDirection, PortId, PwLink, PwNode, PwPort,
    VirtualNodeKind, VirtualNodeSpec,
};

/// Deterministic in-memory [`PipeWireBackend`] requiring no live PipeWire daemon.
#[derive(Debug, Clone)]
pub struct MockPipeWire {
    next_node_id: u32,
    next_port_id: u32,
    next_link_id: u32,
    graph: GraphSnapshot,
}

impl Default for MockPipeWire {
    fn default() -> Self {
        Self::new()
    }
}

impl MockPipeWire {
    /// Creates an empty mock PipeWire graph at 48 kHz / 256 quantum.
    pub const fn new() -> Self {
        Self {
            next_node_id: 1,
            next_port_id: 100,
            next_link_id: 1000,
            graph: GraphSnapshot {
                sample_rate: 48_000,
                quantum: 256,
                default_sink: None,
                default_source: None,
                nodes: Vec::new(),
                ports: Vec::new(),
                links: Vec::new(),
            },
        }
    }

    /// Creates a realistic desktop audio graph (headphones, speakers, mic, and 3 running apps).
    pub fn seeded_desktop() -> Self {
        let mut pw = Self::new();

        let headphones = pw.add_hardware_node(
            "alsa_output.usb-headphones",
            "USB Headphones",
            MediaClass::AudioSink,
            2,
        );
        let _speakers = pw.add_hardware_node(
            "alsa_output.pci-speakers",
            "Desk Speakers",
            MediaClass::AudioSink,
            2,
        );
        let mic = pw.add_hardware_node(
            "alsa_input.usb-mic",
            "USB Condenser Mic",
            MediaClass::AudioSource,
            1,
        );
        pw.graph.default_sink = Some(headphones);
        pw.graph.default_source = Some(mic);

        let firefox = pw.add_app_stream("Firefox", "firefox", Some("Browser"), 2);
        let discord = pw.add_app_stream("Discord", "Discord", Some("Communication"), 2);
        let spotify = pw.add_app_stream("Spotify", "spotify", Some("Music"), 2);

        drop(pw.link_nodes(firefox, headphones));
        drop(pw.link_nodes(discord, headphones));
        drop(pw.link_nodes(spotify, headphones));

        pw
    }

    /// Inserts a hardware sink or source with default audio ports into the mock graph.
    pub fn add_hardware_node(
        &mut self,
        name: &str,
        description: &str,
        media_class: MediaClass,
        channels: u16,
    ) -> NodeId {
        let id = self.alloc_node_id();
        self.graph.nodes.push(PwNode {
            id,
            name: name.to_owned(),
            description: description.to_owned(),
            media_class,
            klang_managed: false,
            passive: false,
            application_name: None,
            binary: None,
            media_role: None,
            target_object: None,
            gain_db: 0.0,
            muted: false,
        });
        match media_class {
            MediaClass::AudioSink | MediaClass::VirtualSink => {
                self.add_ports(id, PortDirection::Input, "playback", channels);
                self.add_ports(id, PortDirection::Output, "monitor", channels);
            }
            MediaClass::AudioSource | MediaClass::VirtualSource => {
                self.add_ports(id, PortDirection::Output, "capture", channels);
            }
            MediaClass::StreamOutputAudio => {
                self.add_ports(id, PortDirection::Output, "output", channels);
            }
            MediaClass::StreamInputAudio => {
                self.add_ports(id, PortDirection::Input, "input", channels);
            }
        }
        id
    }

    /// Inserts a simulated application playback stream into the mock graph.
    pub fn add_app_stream(
        &mut self,
        app_name: &str,
        binary: &str,
        media_role: Option<&str>,
        channels: u16,
    ) -> NodeId {
        let id = self.alloc_node_id();
        self.graph.nodes.push(PwNode {
            id,
            name: app_name.to_owned(),
            description: app_name.to_owned(),
            media_class: MediaClass::StreamOutputAudio,
            klang_managed: false,
            passive: false,
            application_name: Some(app_name.to_owned()),
            binary: Some(binary.to_owned()),
            media_role: media_role.map(ToOwned::to_owned),
            target_object: None,
            gain_db: 0.0,
            muted: false,
        });
        self.add_ports(id, PortDirection::Output, "output", channels);
        id
    }

    fn alloc_node_id(&mut self) -> NodeId {
        let id = NodeId(self.next_node_id);
        self.next_node_id += 1;
        id
    }

    fn alloc_port_id(&mut self) -> PortId {
        let id = PortId(self.next_port_id);
        self.next_port_id += 1;
        id
    }

    fn alloc_link_id(&mut self) -> LinkId {
        let id = LinkId(self.next_link_id);
        self.next_link_id += 1;
        id
    }

    fn add_ports(
        &mut self,
        node_id: NodeId,
        direction: PortDirection,
        prefix: &str,
        channels: u16,
    ) {
        let labels: &[&str] = match channels {
            1 => &["MONO"],
            _ => &["FL", "FR"],
        };
        for &ch in labels {
            let id = self.alloc_port_id();
            self.graph.ports.push(PwPort {
                id,
                node_id,
                name: format!("{prefix}_{ch}"),
                direction,
                channel: Some(ch.to_owned()),
            });
        }
    }

    fn match_port_pairs(&self, output_node: NodeId, input_node: NodeId) -> Vec<(PortId, PortId)> {
        let outs: Vec<&PwPort> = self
            .graph
            .ports
            .iter()
            .filter(|p| p.node_id == output_node && p.direction == PortDirection::Output)
            .collect();
        let ins: Vec<&PwPort> = self
            .graph
            .ports
            .iter()
            .filter(|p| p.node_id == input_node && p.direction == PortDirection::Input)
            .collect();

        if outs.is_empty() || ins.is_empty() {
            return Vec::new();
        }

        // Mono source -> stereo sink fan-out.
        if let [only_out] = outs.as_slice()
            && ins.len() > 1
        {
            return ins.iter().map(|i| (only_out.id, i.id)).collect();
        }

        // Match by canonical channel label first, falling back to positional zip.
        let mut pairs = Vec::new();
        for out_port in &outs {
            if let Some(ch) = &out_port.channel
                && let Some(in_port) = ins
                    .iter()
                    .find(|i| i.channel.as_deref() == Some(ch.as_str()))
            {
                pairs.push((out_port.id, in_port.id));
            }
        }
        if pairs.is_empty() {
            pairs = outs
                .iter()
                .zip(ins.iter())
                .map(|(o, i)| (o.id, i.id))
                .collect();
        }
        pairs
    }
}

impl PipeWireBackend for MockPipeWire {
    fn is_live(&self) -> bool {
        false
    }

    fn snapshot(&self) -> Result<GraphSnapshot> {
        Ok(self.graph.clone())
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
        if self.graph.nodes.iter().any(|n| n.name == spec.node_name) {
            return Err(PwError::DuplicateVirtualNode(spec.node_name.clone()));
        }

        let id = self.alloc_node_id();
        let media_class = match spec.kind {
            VirtualNodeKind::Sink => MediaClass::VirtualSink,
            VirtualNodeKind::Source => MediaClass::VirtualSource,
        };
        self.graph.nodes.push(PwNode {
            id,
            name: spec.node_name.clone(),
            description: spec.description.clone(),
            media_class,
            klang_managed: true,
            passive: true,
            application_name: None,
            binary: None,
            media_role: None,
            target_object: None,
            gain_db: 0.0,
            muted: false,
        });
        match spec.kind {
            VirtualNodeKind::Sink => {
                self.add_ports(id, PortDirection::Input, "playback", spec.channels);
                self.add_ports(id, PortDirection::Output, "monitor", spec.channels);
            }
            VirtualNodeKind::Source => {
                self.add_ports(id, PortDirection::Input, "input", spec.channels);
                self.add_ports(id, PortDirection::Output, "capture", spec.channels);
            }
        }
        Ok(id)
    }

    fn destroy_virtual_node(&mut self, id: NodeId) -> Result<()> {
        let Some(pos) = self.graph.nodes.iter().position(|n| n.id == id) else {
            return Err(PwError::UnknownNode(id));
        };
        if !self.graph.nodes.get(pos).is_some_and(|n| n.klang_managed) {
            return Err(PwError::NotKlangManaged(id));
        }
        self.graph.nodes.remove(pos);
        self.graph.ports.retain(|p| p.node_id != id);
        self.graph
            .links
            .retain(|l| l.output_node != id && l.input_node != id);
        if self.graph.default_sink == Some(id) {
            self.graph.default_sink = None;
        }
        if self.graph.default_source == Some(id) {
            self.graph.default_source = None;
        }
        Ok(())
    }

    fn link_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<Vec<LinkId>> {
        if self.graph.node(output_node).is_none() {
            return Err(PwError::UnknownNode(output_node));
        }
        if self.graph.node(input_node).is_none() {
            return Err(PwError::UnknownNode(input_node));
        }
        let pairs = self.match_port_pairs(output_node, input_node);
        if pairs.is_empty() {
            return Err(PwError::IncompatiblePorts {
                output: output_node,
                input: input_node,
            });
        }
        let mut created = Vec::with_capacity(pairs.len());
        for (output_port, input_port) in pairs {
            if let Some(existing) = self
                .graph
                .links
                .iter()
                .find(|l| l.output_port == output_port && l.input_port == input_port)
            {
                created.push(existing.id);
                continue;
            }
            let link_id = self.alloc_link_id();
            self.graph.links.push(PwLink {
                id: link_id,
                output_node,
                output_port,
                input_node,
                input_port,
            });
            created.push(link_id);
        }
        Ok(created)
    }

    fn unlink_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<()> {
        self.graph
            .links
            .retain(|l| !(l.output_node == output_node && l.input_node == input_node));
        Ok(())
    }

    fn destroy_link(&mut self, id: LinkId) -> Result<()> {
        let Some(pos) = self.graph.links.iter().position(|l| l.id == id) else {
            return Err(PwError::UnknownLink(id));
        };
        self.graph.links.remove(pos);
        Ok(())
    }

    fn set_stream_target_object(
        &mut self,
        stream_node: NodeId,
        target_object: Option<&str>,
    ) -> Result<()> {
        let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == stream_node) else {
            return Err(PwError::UnknownNode(stream_node));
        };
        node.target_object = target_object.map(ToOwned::to_owned);

        // Mirror WirePlumber's metadata-driven relinking in the mock graph.
        if let Some(target_name) = target_object
            && let Some(target_id) = self.graph.node_by_name(target_name).map(|n| n.id)
        {
            self.graph.links.retain(|l| l.output_node != stream_node);
            drop(self.link_nodes(stream_node, target_id));
        }
        Ok(())
    }

    fn set_default_node(&mut self, kind: VirtualNodeKind, node_id: NodeId) -> Result<()> {
        if self.graph.node(node_id).is_none() {
            return Err(PwError::UnknownNode(node_id));
        }
        match kind {
            VirtualNodeKind::Sink => self.graph.default_sink = Some(node_id),
            VirtualNodeKind::Source => self.graph.default_source = Some(node_id),
        }
        Ok(())
    }

    fn set_node_volume(
        &mut self,
        node_id: NodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
    ) -> Result<()> {
        let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == node_id) else {
            return Err(PwError::UnknownNode(node_id));
        };
        if let Some(db) = gain_db {
            if !db.is_finite() {
                return Err(PwError::InvalidSpec("gain_db must be finite".to_owned()));
            }
            node.gain_db = db;
        }
        if let Some(m) = muted {
            node.muted = m;
        }
        Ok(())
    }
}
