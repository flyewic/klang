//! PipeWire backend abstraction, WirePlumber-safe metadata routing, rule matcher, and
//! deterministic [`MockPipeWire`] backend for headless tests.

mod error;
mod live;
mod mock;
mod model;
mod reconcile;
mod routing;

/// PipeWire node property marking nodes created and owned by `klangd`.
pub const MANAGED_PROPERTY: &str = "klang.managed";

/// PipeWire `default` metadata key honored by WirePlumber for stream target routing.
pub const TARGET_OBJECT_METADATA_KEY: &str = "target.object";

pub use error::{PwError, Result};
pub use live::LivePipeWire;
pub use mock::MockPipeWire;
pub use model::{
    GraphIndex, GraphSnapshot, LinkId, MediaClass, NodeId, PortDirection, PortId, PwCardProfile,
    PwDevice, PwLink, PwNode, PwPort, VirtualNodeKind, VirtualNodeSpec,
};
pub use reconcile::{DesiredLink, DesiredTopology, ReconcileReport, reconcile_topology};
pub use routing::{MatchRule, RuleField, glob_matches_ignore_case, match_stream_to_target};

/// Connects to the live PipeWire daemon, falling back to [`MockPipeWire::seeded_desktop`]
/// when no PipeWire server is reachable (e.g. headless CI).
pub fn connect_or_mock() -> Box<dyn PipeWireBackend> {
    connect_or_mock_with_wake(None)
}

/// Connects to the live PipeWire daemon with an optional external-graph wake callback, falling
/// back to [`MockPipeWire::seeded_desktop`] when no PipeWire server is reachable.
pub fn connect_or_mock_with_wake(
    graph_wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) -> Box<dyn PipeWireBackend> {
    match LivePipeWire::connect_with_wake(graph_wake) {
        Ok(live) => Box::new(live),
        Err(err) => {
            tracing::warn!(error = %err, "PipeWire unavailable; falling back to MockPipeWire");
            Box::new(MockPipeWire::seeded_desktop())
        }
    }
}

/// Real-time planar audio processor attached to a Klang-managed virtual node.
///
/// Implementations run inside PipeWire's RT `process` callback and must never allocate,
/// acquire blocking locks, perform syscalls, or panic.
pub trait AudioProcessor: Send {
    /// Processes planar audio in-place across 1 or more equal-length channel slices.
    fn process_planar(&mut self, channels: &mut [&mut [f32]]);

    /// Largest block [`process_planar`](Self::process_planar) accepts in one call; longer
    /// PipeWire cycles are split into chunks of at most this many frames.
    fn max_block_frames(&self) -> usize {
        usize::MAX
    }
}

/// Abstraction over a live PipeWire daemon or an in-memory mock ([`MockPipeWire`]).
pub trait PipeWireBackend: Send + std::fmt::Debug {
    /// Returns `true` when backed by a live PipeWire daemon.
    fn is_live(&self) -> bool;

    /// Returns a consistent point-in-time snapshot of the PipeWire audio graph.
    ///
    /// # Errors
    /// Returns [`PwError`] if the graph state cannot be read.
    fn snapshot(&self) -> Result<GraphSnapshot>;

    /// Creates a Klang-managed virtual sink or virtual source node (`klang.managed = true`,
    /// `node.passive = true`).
    ///
    /// # Errors
    /// Returns [`PwError`] if the spec is invalid, duplicate, or rejected by PipeWire.
    fn create_virtual_node(&mut self, spec: &VirtualNodeSpec) -> Result<NodeId>;

    /// Creates a hidden standalone `pw_filter` DSP node with no `media.class` (invisible to
    /// desktop device pickers and WirePlumber, e.g. for per-send gain trim nodes).
    ///
    /// Backends that do not distinguish filter nodes from virtual nodes fall back to
    /// [`Self::create_virtual_node`].
    ///
    /// # Errors
    /// Returns [`PwError`] if the spec is invalid or rejected by PipeWire.
    fn create_filter_node(&mut self, spec: &VirtualNodeSpec) -> Result<NodeId> {
        self.create_virtual_node(spec)
    }

    /// Destroys a previously created Klang-managed virtual node and its links.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::NotKlangManaged`].
    fn destroy_virtual_node(&mut self, id: NodeId) -> Result<()>;

    /// Links `output_node` to `input_node` using channel-matched audio ports (or mono fan-out).
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::IncompatiblePorts`].
    fn link_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<Vec<LinkId>>;

    /// Links explicit `(output_port, input_port)` pairs between `output_node` and `input_node`.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::IncompatiblePorts`].
    fn link_ports(
        &mut self,
        output_node: NodeId,
        input_node: NodeId,
        pairs: &[(PortId, PortId)],
    ) -> Result<Vec<LinkId>> {
        let _ = (output_node, input_node, pairs);
        Err(PwError::Backend(
            "explicit port_pairs linking is not supported by this backend".to_owned(),
        ))
    }

    /// Removes all PipeWire links between `output_node` and `input_node`.
    ///
    /// # Errors
    /// Returns [`PwError`] if removing links fails.
    fn unlink_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<()>;

    /// Destroys a single PipeWire link by ID.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownLink`] if the link does not exist.
    fn destroy_link(&mut self, id: LinkId) -> Result<()>;

    /// Sets or clears PipeWire's `target.object` metadata on `stream_node` so WirePlumber
    /// routes the stream to the requested target without fighting `klangd`.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] if `stream_node` does not exist.
    fn set_stream_target_object(
        &mut self,
        stream_node: NodeId,
        target_object: Option<&str>,
    ) -> Result<()>;

    /// Sets the system default sink or source via PipeWire metadata.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] if `node_id` does not exist, or [`PwError::InvalidSpec`]
    /// if the node's media class does not match `kind`.
    fn set_default_node(&mut self, kind: VirtualNodeKind, node_id: NodeId) -> Result<()>;

    /// Switches a PipeWire hardware audio device (`Audio/Device`) to `profile_index`.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::InvalidSpec`] if the device or profile
    /// index is unknown, or [`PwError::Backend`] if PipeWire rejects the update.
    fn set_device_profile(&mut self, device_id: NodeId, profile_index: u32) -> Result<()> {
        let _ = (device_id, profile_index);
        Err(PwError::Backend(
            "hardware device profile switching is not supported by this backend".to_owned(),
        ))
    }

    /// Updates PipeWire's clock sample rate and/or quantum (`Some(0)` resets to auto).
    ///
    /// # Errors
    /// Returns [`PwError::Backend`] if the settings metadata cannot be updated.
    fn set_clock(&mut self, sample_rate: Option<u32>, quantum: Option<u32>) -> Result<()> {
        let _ = (sample_rate, quantum);
        Ok(())
    }

    /// Cumulative xrun event count observed on live RT callbacks (0 in mock mode).
    fn xrun_count(&self) -> u64 {
        0
    }

    /// Updates gain (dB) and/or mute state on any PipeWire node.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::InvalidSpec`].
    fn set_node_volume(
        &mut self,
        node_id: NodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
    ) -> Result<()>;

    /// Attaches or replaces an inline real-time [`AudioProcessor`] on a Klang-managed virtual node.
    ///
    /// On live PipeWire each Klang virtual node carries a hidden `pw_filter` insert whose
    /// real-time `process` callback runs the attached processor in place (pass-through when
    /// `None`).
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::NotKlangManaged`] if `node_id` is invalid.
    fn attach_audio_processor(
        &mut self,
        node_id: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        drop((node_id, processor));
        Ok(())
    }

    /// Attaches, replaces, or (with `None`) removes a passive input-only telemetry tap on a
    /// hardware sink or source (without inserting into the audio signal path or altering latency).
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] or [`PwError::InvalidSpec`] if `device` is not a
    /// hardware sink or source.
    fn attach_passive_tap(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        drop((device, processor));
        Ok(())
    }

    /// Attaches, replaces, or (with `None`) removes the inline DSP insert on a hardware sink or
    /// source (device FX).
    ///
    /// Everything played to a sink, or captured from a source, then passes through
    /// `processor`. The device keeps its node ID and name in snapshots.
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] for an unknown node, [`PwError::InvalidSpec`] for a node
    /// that is not a hardware sink or source, or [`PwError::Backend`] if the backend cannot
    /// insert processing.
    fn attach_device_processor(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        match processor {
            None => Ok(()),
            Some(_) => Err(PwError::Backend(format!(
                "device FX is not supported by this backend (node {device})"
            ))),
        }
    }

    /// Pumps one planar stereo audio block through a node's attached [`AudioProcessor`]
    /// (supported by [`MockPipeWire`] for headless DSP/telemetry tests; no-op on live PipeWire).
    ///
    /// # Errors
    /// Returns [`PwError::UnknownNode`] if `node_id` does not exist.
    fn pump_audio(&mut self, node_id: NodeId, left: &mut [f32], right: &mut [f32]) -> Result<()> {
        let _ = (node_id, left, right);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_pipewire_virtual_node_lifecycle_and_metadata_routing() {
        let mut pw = MockPipeWire::seeded_desktop();
        assert!(!pw.is_live());

        let comms_id = pw
            .create_virtual_node(&VirtualNodeSpec {
                node_name: "klang.sink.comms".to_owned(),
                description: "Klang Comms".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
            })
            .unwrap();

        let snap = pw.snapshot().unwrap();
        let discord_id = snap
            .nodes
            .iter()
            .find(|n| n.binary.as_deref() == Some("Discord"))
            .unwrap()
            .id;
        let headphones_id = snap.default_sink.unwrap();

        // Route Discord via WirePlumber-compatible target.object metadata.
        pw.set_stream_target_object(discord_id, Some("klang.sink.comms"))
            .unwrap();
        let links = pw.link_nodes(comms_id, headphones_id).unwrap();
        assert_eq!(links.len(), 2);

        let after = pw.snapshot().unwrap();
        assert_eq!(
            after.node(discord_id).unwrap().target_object.as_deref(),
            Some("klang.sink.comms")
        );
        assert!(
            after
                .links
                .iter()
                .any(|l| l.output_node == discord_id && l.input_node == comms_id)
        );

        // Destroying a non-Klang hardware node must fail.
        assert!(matches!(
            pw.destroy_virtual_node(headphones_id),
            Err(PwError::NotKlangManaged(_))
        ));

        // Destroying the virtual node cleans up its ports and links.
        pw.destroy_virtual_node(comms_id).unwrap();
        let final_snap = pw.snapshot().unwrap();
        assert!(final_snap.node(comms_id).is_none());
        assert!(
            !final_snap
                .links
                .iter()
                .any(|l| l.output_node == comms_id || l.input_node == comms_id)
        );
    }

    #[test]
    fn mock_pipewire_mono_mic_fans_out_to_stereo_virtual_source() {
        let mut pw = MockPipeWire::seeded_desktop();
        let mic_id = pw.snapshot().unwrap().default_source.unwrap();
        let stream_mic = pw
            .create_virtual_node(&VirtualNodeSpec {
                node_name: "klang.source.mic".to_owned(),
                description: "Processed Mic".to_owned(),
                kind: VirtualNodeKind::Source,
                channels: 2,
            })
            .unwrap();

        let links = pw.link_nodes(mic_id, stream_mic).unwrap();
        assert_eq!(links.len(), 2);
    }
}
