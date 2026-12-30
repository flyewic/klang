//! Deterministic in-memory PipeWire backend for headless unit and integration tests.

use std::collections::HashMap;
use std::fmt;

use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, MONO_CHANNELS, MediaClass, NodeId, PortDirection, PortId, PwLink,
    PwNode, PwPort, STEREO_CHANNELS, VirtualNodeKind, VirtualNodeSpec, validate_gain_db,
};
use crate::{AudioProcessor, PipeWireBackend};

/// Deterministic in-memory [`PipeWireBackend`] requiring no live PipeWire daemon.
pub struct MockPipeWire {
    next_node_id: u32,
    next_port_id: u32,
    next_link_id: u32,
    graph: GraphSnapshot,
    processors: HashMap<NodeId, Box<dyn AudioProcessor>>,
    passive_taps: HashMap<NodeId, Box<dyn AudioProcessor>>,
}

impl fmt::Debug for MockPipeWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockPipeWire")
            .field("next_node_id", &self.next_node_id)
            .field("graph", &self.graph)
            .field("attached_processors", &self.processors.len())
            .finish_non_exhaustive()
    }
}

impl Default for MockPipeWire {
    fn default() -> Self {
        Self::new()
    }
}

impl MockPipeWire {
    /// Creates an empty mock PipeWire graph at 48 kHz / 256 quantum.
    pub fn new() -> Self {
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
                devices: Vec::new(),
            },
            processors: HashMap::new(),
            passive_taps: HashMap::new(),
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
        pw.graph.devices.push(crate::model::PwDevice {
            id: NodeId(900),
            name: "alsa_card.usb-headphones".to_owned(),
            description: "USB Audio Interface".to_owned(),
            active_profile_index: Some(1),
            profiles: vec![
                crate::model::PwCardProfile {
                    index: 0,
                    name: "off".to_owned(),
                    description: "Off".to_owned(),
                    available: true,
                },
                crate::model::PwCardProfile {
                    index: 1,
                    name: "output:analog-stereo".to_owned(),
                    description: "Analog Stereo Output".to_owned(),
                    available: true,
                },
                crate::model::PwCardProfile {
                    index: 2,
                    name: "pro-audio".to_owned(),
                    description: "Pro Audio".to_owned(),
                    available: true,
                },
            ],
        });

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
            media_name: None,
            binary: None,
            media_role: None,
            pid: None,
            icon_name: None,
            target_object: None,
            device_serial: None,
            bluetooth_address: None,
            audio_channels: (channels > 0).then_some(channels),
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

    /// Removes any node (including simulated hardware devices) and its ports/links to simulate hotplug unplug.
    pub fn remove_node(&mut self, id: NodeId) {
        self.graph.nodes.retain(|n| n.id != id);
        self.graph.ports.retain(|p| p.node_id != id);
        self.graph
            .links
            .retain(|l| l.output_node != id && l.input_node != id);
        self.processors.remove(&id);
        if self.graph.default_sink == Some(id) {
            self.graph.default_sink = None;
        }
        if self.graph.default_source == Some(id) {
            self.graph.default_source = None;
        }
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
            media_name: Some(app_name.to_owned()),
            binary: Some(binary.to_owned()),
            media_role: media_role.map(ToOwned::to_owned),
            pid: None,
            icon_name: None,
            target_object: None,
            device_serial: None,
            bluetooth_address: None,
            audio_channels: (channels > 0).then_some(channels),
            gain_db: 0.0,
            muted: false,
        });
        self.add_ports(id, PortDirection::Output, "output", channels);
        id
    }

    /// Adds a single port to an existing mock node (for simulating staggered PipeWire port arrival).
    pub fn add_node_port(
        &mut self,
        node_id: NodeId,
        direction: PortDirection,
        name: &str,
        channel: Option<&str>,
    ) -> PortId {
        let id = self.alloc_port_id();
        self.graph.ports.push(PwPort {
            id,
            node_id,
            name: name.to_owned(),
            direction,
            channel: channel.map(ToOwned::to_owned),
        });
        id
    }

    /// Updates a mock node's declared `audio.channels` property.
    pub fn set_node_audio_channels(&mut self, node_id: NodeId, channels: Option<u16>) {
        if let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == node_id) {
            node.audio_channels = channels;
        }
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

    fn channel_labels(channels: u16) -> Vec<String> {
        const QUAD: &[&str] = &["FL", "FR", "RL", "RR"];
        const SURROUND_5_1: &[&str] = &["FL", "FR", "FC", "LFE", "RL", "RR"];
        const SURROUND_7_1: &[&str] = &["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"];

        match channels {
            0 => Vec::new(),
            1 => MONO_CHANNELS.iter().map(|&s| s.to_owned()).collect(),
            2 => STEREO_CHANNELS.iter().map(|&s| s.to_owned()).collect(),
            4 => QUAD.iter().map(|&s| s.to_owned()).collect(),
            6 => SURROUND_5_1.iter().map(|&s| s.to_owned()).collect(),
            8 => SURROUND_7_1.iter().map(|&s| s.to_owned()).collect(),
            n => (0..n).map(|i| format!("AUX{i}")).collect(),
        }
    }

    fn add_ports(
        &mut self,
        node_id: NodeId,
        direction: PortDirection,
        prefix: &str,
        channels: u16,
    ) {
        for ch in Self::channel_labels(channels) {
            let id = self.alloc_port_id();
            self.graph.ports.push(PwPort {
                id,
                node_id,
                name: format!("{prefix}_{ch}"),
                direction,
                channel: Some(ch),
            });
        }
    }

    fn insert_links(
        &mut self,
        output_node: NodeId,
        input_node: NodeId,
        pairs: &[(PortId, PortId)],
    ) -> Vec<LinkId> {
        let mut created = Vec::with_capacity(pairs.len());
        for &(output_port, input_port) in pairs {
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
        created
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
        spec.validate()?;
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
            media_name: None,
            binary: None,
            media_role: None,
            pid: None,
            icon_name: None,
            target_object: None,
            device_serial: None,
            bluetooth_address: None,
            audio_channels: (spec.channels > 0).then_some(spec.channels),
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
        let Some(node) = self.graph.node(id) else {
            return Err(PwError::UnknownNode(id));
        };
        if !node.klang_managed {
            return Err(PwError::NotKlangManaged(id));
        }
        self.graph.remove_node(id);
        self.processors.remove(&id);
        Ok(())
    }

    fn link_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<Vec<LinkId>> {
        let pairs = self.graph.validated_link_pairs(output_node, input_node)?;
        Ok(self.insert_links(output_node, input_node, &pairs))
    }

    fn link_ports(
        &mut self,
        output_node: NodeId,
        input_node: NodeId,
        pairs: &[(PortId, PortId)],
    ) -> Result<Vec<LinkId>> {
        let validated = self
            .graph
            .validate_explicit_port_pairs(output_node, input_node, pairs)?;
        Ok(self.insert_links(output_node, input_node, &validated))
    }

    fn set_clock(&mut self, sample_rate: Option<u32>, quantum: Option<u32>) -> Result<()> {
        if let Some(rate) = sample_rate {
            self.graph.sample_rate = if rate == 0 { 48_000 } else { rate };
        }
        if let Some(q) = quantum {
            self.graph.quantum = if q == 0 { 256 } else { q };
        }
        Ok(())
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
        let media_class = {
            let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == stream_node) else {
                return Err(PwError::UnknownNode(stream_node));
            };
            node.target_object = target_object.map(ToOwned::to_owned);
            node.media_class
        };

        // Mirror WirePlumber's metadata-driven relinking in the mock graph.
        match target_object {
            Some(target_name) => {
                if let Some(target_id) = self.graph.node_by_name(target_name).map(|n| n.id) {
                    if media_class == MediaClass::StreamInputAudio {
                        self.graph.links.retain(|l| l.input_node != stream_node);
                        drop(self.link_nodes(target_id, stream_node));
                    } else {
                        self.graph.links.retain(|l| l.output_node != stream_node);
                        drop(self.link_nodes(stream_node, target_id));
                    }
                }
            }
            None => match media_class {
                MediaClass::StreamOutputAudio => {
                    self.graph.links.retain(|l| l.output_node != stream_node);
                    if let Some(default_sink) = self.graph.default_sink {
                        drop(self.link_nodes(stream_node, default_sink));
                    }
                }
                MediaClass::StreamInputAudio => {
                    self.graph.links.retain(|l| l.input_node != stream_node);
                    if let Some(default_source) = self.graph.default_source {
                        drop(self.link_nodes(default_source, stream_node));
                    }
                }
                MediaClass::AudioSink
                | MediaClass::AudioSource
                | MediaClass::VirtualSink
                | MediaClass::VirtualSource => {
                    self.graph.links.retain(|l| l.output_node != stream_node);
                }
            },
        }
        Ok(())
    }

    fn set_default_node(&mut self, kind: VirtualNodeKind, node_id: NodeId) -> Result<()> {
        let _node = self.graph.validate_default_node(kind, node_id)?;
        match kind {
            VirtualNodeKind::Sink => self.graph.default_sink = Some(node_id),
            VirtualNodeKind::Source => self.graph.default_source = Some(node_id),
        }
        Ok(())
    }

    fn set_device_profile(&mut self, device_id: NodeId, profile_index: u32) -> Result<()> {
        let Some(dev) = self.graph.devices.iter_mut().find(|d| d.id == device_id) else {
            return Err(PwError::UnknownNode(device_id));
        };
        if !dev.profiles.iter().any(|p| p.index == profile_index) {
            return Err(PwError::InvalidSpec(format!(
                "device {device_id} has no profile index {profile_index}"
            )));
        }
        dev.active_profile_index = Some(profile_index);
        Ok(())
    }

    fn set_node_volume(
        &mut self,
        node_id: NodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
    ) -> Result<()> {
        validate_gain_db(gain_db)?;
        let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == node_id) else {
            return Err(PwError::UnknownNode(node_id));
        };
        if let Some(db) = gain_db {
            node.gain_db = db;
        }
        if let Some(m) = muted {
            node.muted = m;
        }
        Ok(())
    }

    fn attach_audio_processor(
        &mut self,
        node_id: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        let Some(node) = self.graph.node(node_id) else {
            return Err(PwError::UnknownNode(node_id));
        };
        if !node.klang_managed {
            return Err(PwError::NotKlangManaged(node_id));
        }
        if let Some(proc) = processor {
            self.processors.insert(node_id, proc);
        } else {
            self.processors.remove(&node_id);
        }
        Ok(())
    }

    fn attach_device_processor(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        let Some(node) = self.graph.node(device) else {
            return Err(PwError::UnknownNode(device));
        };
        let side = match node.media_class {
            MediaClass::AudioSink => PortDirection::Input,
            MediaClass::AudioSource => PortDirection::Output,
            MediaClass::VirtualSink
            | MediaClass::VirtualSource
            | MediaClass::StreamOutputAudio
            | MediaClass::StreamInputAudio => {
                return Err(PwError::InvalidSpec(format!(
                    "node {device} is not a hardware sink or source"
                )));
            }
        };
        if let Some(proc) = processor {
            let channels = self
                .graph
                .ports
                .iter()
                .filter(|p| p.node_id == device && p.direction == side)
                .count();
            if !(1..=usize::from(crate::model::MAX_CHANNELS)).contains(&channels) {
                return Err(PwError::InvalidSpec(format!(
                    "device FX supports 1..=8 channel devices; {} has {channels} channels",
                    node.name
                )));
            }
            self.processors.insert(device, proc);
        } else {
            self.processors.remove(&device);
        }
        Ok(())
    }

    fn attach_passive_tap(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        let Some(node) = self.graph.node(device) else {
            return Err(PwError::UnknownNode(device));
        };
        if !matches!(
            node.media_class,
            MediaClass::AudioSink | MediaClass::AudioSource
        ) {
            return Err(PwError::InvalidSpec(format!(
                "node {device} is not a hardware sink or source"
            )));
        }
        if let Some(proc) = processor {
            self.passive_taps.insert(device, proc);
        } else {
            self.passive_taps.remove(&device);
        }
        Ok(())
    }

    fn pump_audio(&mut self, node_id: NodeId, left: &mut [f32], right: &mut [f32]) -> Result<()> {
        if self.graph.node(node_id).is_none() {
            return Err(PwError::UnknownNode(node_id));
        }
        if let Some(proc) = self.processors.get_mut(&node_id) {
            let mut channels = [left, right];
            proc.process_planar(&mut channels);
        } else if let Some(tap) = self.passive_taps.get_mut(&node_id) {
            let mut l_copy = left.to_vec();
            let mut r_copy = right.to_vec();
            let mut channels = [l_copy.as_mut_slice(), r_copy.as_mut_slice()];
            tap.process_planar(&mut channels);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_default_node_rejects_mismatched_media_class() {
        let mut pw = MockPipeWire::seeded_desktop();
        let snap = pw.snapshot().unwrap();
        let headphones = snap.default_sink.unwrap();
        let mic = snap.default_source.unwrap();
        let discord = snap
            .nodes
            .iter()
            .find(|n| n.binary.as_deref() == Some("Discord"))
            .unwrap()
            .id;

        assert!(matches!(
            pw.set_default_node(VirtualNodeKind::Sink, mic),
            Err(PwError::InvalidSpec(_))
        ));
        assert!(matches!(
            pw.set_default_node(VirtualNodeKind::Sink, discord),
            Err(PwError::InvalidSpec(_))
        ));
        assert!(matches!(
            pw.set_default_node(VirtualNodeKind::Source, headphones),
            Err(PwError::InvalidSpec(_))
        ));
        assert!(matches!(
            pw.set_default_node(VirtualNodeKind::Source, discord),
            Err(PwError::InvalidSpec(_))
        ));

        // Valid sink and virtual sink assignments succeed.
        let speakers = snap.node_by_name("alsa_output.pci-speakers").unwrap().id;
        pw.set_default_node(VirtualNodeKind::Sink, speakers)
            .unwrap();
        assert_eq!(pw.snapshot().unwrap().default_sink, Some(speakers));

        let vsource = pw
            .create_virtual_node(&VirtualNodeSpec {
                node_name: "klang.source.mic".to_owned(),
                description: "Virtual Mic".to_owned(),
                kind: VirtualNodeKind::Source,
                channels: 2,
            })
            .unwrap();
        pw.set_default_node(VirtualNodeKind::Source, vsource)
            .unwrap();
        assert_eq!(pw.snapshot().unwrap().default_source, Some(vsource));
    }

    #[test]
    fn hardware_and_stream_nodes_generate_requested_channel_ports() {
        let mut pw = MockPipeWire::new();
        let surround_sink = pw.add_hardware_node(
            "alsa_output.surround-51",
            "5.1 Receiver",
            MediaClass::AudioSink,
            6,
        );
        let surround_stream = pw.add_app_stream("mpv", "mpv", Some("Video"), 6);
        let aux_source = pw.add_hardware_node(
            "alsa_input.interface-3ch",
            "3ch Interface",
            MediaClass::AudioSource,
            3,
        );
        let zero_node = pw.add_hardware_node("empty", "Empty", MediaClass::AudioSource, 0);

        let snap = pw.snapshot().unwrap();
        let sink_inputs: Vec<&str> = snap
            .ports
            .iter()
            .filter(|p| p.node_id == surround_sink && p.direction == PortDirection::Input)
            .filter_map(|p| p.channel.as_deref())
            .collect();
        assert_eq!(sink_inputs, vec!["FL", "FR", "FC", "LFE", "RL", "RR"]);

        let aux_outputs: Vec<&str> = snap
            .ports
            .iter()
            .filter(|p| p.node_id == aux_source && p.direction == PortDirection::Output)
            .filter_map(|p| p.channel.as_deref())
            .collect();
        assert_eq!(aux_outputs, vec!["AUX0", "AUX1", "AUX2"]);

        assert!(snap.ports.iter().all(|p| p.node_id != zero_node));

        let links = pw.link_nodes(surround_stream, surround_sink).unwrap();
        assert_eq!(links.len(), 6);

        // Mono output into a 5.1 sink must not fan out across all 6 channels.
        let mono_mic = pw.add_hardware_node(
            "alsa_input.mono-mic",
            "Mono Mic",
            MediaClass::AudioSource,
            1,
        );
        let mono_links = pw.link_nodes(mono_mic, surround_sink).unwrap();
        assert_eq!(mono_links.len(), 1);
    }

    #[test]
    fn clearing_target_object_reconciles_stream_to_default_route() {
        let mut pw = MockPipeWire::seeded_desktop();
        let comms = pw
            .create_virtual_node(&VirtualNodeSpec {
                node_name: "klang.sink.comms".to_owned(),
                description: "Klang Comms".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
            })
            .unwrap();
        let snap = pw.snapshot().unwrap();
        let headphones = snap.default_sink.unwrap();
        let discord = snap
            .nodes
            .iter()
            .find(|n| n.binary.as_deref() == Some("Discord"))
            .unwrap()
            .id;

        pw.set_stream_target_object(discord, Some("klang.sink.comms"))
            .unwrap();
        let routed = pw.snapshot().unwrap();
        assert!(
            routed
                .links
                .iter()
                .any(|l| l.output_node == discord && l.input_node == comms)
        );
        assert!(
            !routed
                .links
                .iter()
                .any(|l| l.output_node == discord && l.input_node == headphones)
        );

        // Clearing target.object must unlink comms and restore the default sink route.
        pw.set_stream_target_object(discord, None).unwrap();
        let cleared = pw.snapshot().unwrap();
        assert_eq!(cleared.node(discord).unwrap().target_object, None);
        assert!(
            !cleared
                .links
                .iter()
                .any(|l| l.output_node == discord && l.input_node == comms)
        );
        assert!(
            cleared
                .links
                .iter()
                .any(|l| l.output_node == discord && l.input_node == headphones)
        );
    }

    #[test]
    fn clearing_target_object_reconciles_capture_stream_to_default_source() {
        let mut pw = MockPipeWire::seeded_desktop();
        let default_mic = pw.snapshot().unwrap().default_source.unwrap();
        let vsource = pw
            .create_virtual_node(&VirtualNodeSpec {
                node_name: "klang.source.clean-mic".to_owned(),
                description: "Clean Mic".to_owned(),
                kind: VirtualNodeKind::Source,
                channels: 1,
            })
            .unwrap();
        let capture = pw.add_hardware_node(
            "obs-capture",
            "OBS Capture",
            MediaClass::StreamInputAudio,
            1,
        );

        pw.set_stream_target_object(capture, Some("klang.source.clean-mic"))
            .unwrap();
        let routed = pw.snapshot().unwrap();
        assert!(
            routed
                .links
                .iter()
                .any(|l| l.output_node == vsource && l.input_node == capture)
        );

        pw.set_stream_target_object(capture, None).unwrap();
        let cleared = pw.snapshot().unwrap();
        assert_eq!(cleared.node(capture).unwrap().target_object, None);
        assert!(
            !cleared
                .links
                .iter()
                .any(|l| l.output_node == vsource && l.input_node == capture)
        );
        assert!(
            cleared
                .links
                .iter()
                .any(|l| l.output_node == default_mic && l.input_node == capture)
        );
    }
}
