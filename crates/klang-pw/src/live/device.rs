//! Device FX inserts on live PipeWire.
//!
//! WirePlumber cannot route into a bare `pw_filter`, so a hardware device's insert is a hidden
//! Klang virtual node (null-audio-sink adapter plus its own `pw_filter` DSP insert, see
//! `filter`) linked into the device:
//!
//! - sink: `apps -> klang.sink.fx.<device> -> DSP -> device`
//! - source: `device -> DSP -> klang.source.fx.<device> -> apps`
//!
//! Attaching the insert moves the device's traffic onto it: the default sink or source, stream
//! `target.object` overrides naming the device, and existing links. Removing it moves the
//! traffic back. `view::fold_devices` keeps the insert out of client snapshots.

use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::view::DeviceFold;
use super::{LivePipeWire, PwCommand};
use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, MediaClass, NodeId, PortDirection, PortId, VirtualNodeKind,
    VirtualNodeSpec,
};
use crate::{AudioProcessor, PipeWireBackend as _};

/// Longest wait for a new insert's ports before moving traffic onto it.
const PORT_WAIT: Duration = Duration::from_secs(2);
const PORT_POLL: Duration = Duration::from_millis(20);

/// A live device FX insert.
#[derive(Debug, Clone)]
pub(super) struct DeviceInsert {
    /// The insert's virtual node.
    insert: NodeId,
    kind: VirtualNodeKind,
    device_name: String,
    insert_name: String,
}

impl DeviceInsert {
    /// The device side clients connect to: inputs of a sink, outputs of a source.
    const fn side(&self) -> PortDirection {
        side_of(self.kind)
    }
}

const fn side_of(kind: VirtualNodeKind) -> PortDirection {
    match kind {
        VirtualNodeKind::Sink => PortDirection::Input,
        VirtualNodeKind::Source => PortDirection::Output,
    }
}

/// `node.name` of the insert for the device named `device_name`.
fn insert_node_name(kind: VirtualNodeKind, device_name: &str) -> String {
    match kind {
        VirtualNodeKind::Sink => format!("klang.sink.fx.{device_name}"),
        VirtualNodeKind::Source => format!("klang.source.fx.{device_name}"),
    }
}

/// One end of a traffic move: a node and the `node.name` defaults and targets use for it.
struct Endpoint<'a> {
    id: NodeId,
    name: &'a str,
}

impl LivePipeWire {
    /// View folds for every live device insert.
    pub(super) fn device_folds(&self) -> Vec<DeviceFold> {
        self.device_inserts
            .iter()
            .map(|(&device, entry)| DeviceFold {
                device,
                insert: entry.insert,
                side: entry.side(),
            })
            .collect()
    }

    /// The insert's `node.name` when `name` is a device that has one.
    pub(super) fn insert_name_for(&self, name: &str) -> Option<&str> {
        self.device_inserts
            .values()
            .find(|entry| entry.device_name == name)
            .map(|entry| entry.insert_name.as_str())
    }

    /// The insert's `node.name` when `device` has one.
    pub(super) fn insert_name_of(&self, device: NodeId) -> Option<&str> {
        self.device_inserts
            .get(&device)
            .map(|entry| entry.insert_name.as_str())
    }

    /// Backs [`PipeWireBackend::attach_device_processor`].
    pub(super) fn attach_device(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        let existing = self.device_inserts.get(&device).map(|entry| entry.insert);
        match (processor, existing) {
            (None, None) => Ok(()),
            (None, Some(_)) => {
                self.remove_device_insert(device);
                Ok(())
            }
            (Some(processor), Some(insert)) => self.attach_audio_processor(insert, Some(processor)),
            (Some(processor), None) => {
                let insert = self.create_device_insert(device)?;
                if let Err(err) = self.attach_audio_processor(insert, Some(processor)) {
                    self.remove_device_insert(device);
                    return Err(err);
                }
                Ok(())
            }
        }
    }

    fn create_device_insert(&mut self, device: NodeId) -> Result<NodeId> {
        let raw = self.raw_snapshot()?;
        let node = raw.node(device).ok_or(PwError::UnknownNode(device))?;
        let kind = match node.media_class {
            MediaClass::AudioSink => VirtualNodeKind::Sink,
            MediaClass::AudioSource => VirtualNodeKind::Source,
            MediaClass::VirtualSink
            | MediaClass::VirtualSource
            | MediaClass::StreamOutputAudio
            | MediaClass::StreamInputAudio => {
                return Err(PwError::InvalidSpec(format!(
                    "node {device} is not a hardware sink or source"
                )));
            }
        };
        let side = side_of(kind);
        let channels = raw
            .ports
            .iter()
            .filter(|p| p.node_id == device && p.direction == side)
            .count();
        let Ok(channels @ 1..=8) = u16::try_from(channels) else {
            return Err(PwError::InvalidSpec(format!(
                "device FX supports 1..=8 channel devices; {} has {channels} channels",
                node.name
            )));
        };
        let device_name = node.name.clone();
        let insert_name = insert_node_name(kind, &device_name);
        let spec = VirtualNodeSpec {
            node_name: insert_name.clone(),
            description: format!("{} FX", node.description),
            kind,
            channels,
        };

        let insert = self.create_virtual_node(&spec)?;
        if !self.inserts.contains_key(&insert) {
            if let Err(cleanup) = self.destroy_virtual_node(insert) {
                warn!(
                    node = insert.0,
                    error = %cleanup,
                    "failed to remove device insert without DSP filter"
                );
            }
            return Err(PwError::Backend(format!(
                "device insert {insert_name} created without a DSP filter"
            )));
        }
        let linked = match kind {
            VirtualNodeKind::Sink => self.link_nodes(insert, device),
            VirtualNodeKind::Source => self.link_nodes(device, insert),
        };
        if let Err(err) = linked {
            if let Err(cleanup) = self.destroy_virtual_node(insert) {
                warn!(node = insert.0, error = %cleanup, "failed to remove unlinked device insert");
            }
            return Err(err);
        }

        // WirePlumber configures the null sink's ports after it registers; traffic can only
        // move once the client-facing side exists.
        if !self.wait_for_ports(insert, side, usize::from(channels)) {
            warn!(insert = %insert_name, "device insert ports are late; links may stay on the device");
        }

        let entry = DeviceInsert {
            insert,
            kind,
            device_name,
            insert_name,
        };
        self.move_traffic(
            &entry,
            &Endpoint {
                id: device,
                name: &entry.device_name,
            },
            &Endpoint {
                id: insert,
                name: &entry.insert_name,
            },
        );
        drop(self.tx.send(PwCommand::SetVolumeMirror { insert, device }));
        self.device_inserts.insert(device, entry);
        Ok(insert)
    }

    /// Waits up to [`PORT_WAIT`] for `node` to have `count` raw ports on `side`.
    fn wait_for_ports(&self, node: NodeId, side: PortDirection, count: usize) -> bool {
        let deadline = Instant::now() + PORT_WAIT;
        loop {
            let ready = self.raw_snapshot().is_ok_and(|raw| {
                raw.ports
                    .iter()
                    .filter(|p| p.node_id == node && p.direction == side)
                    .count()
                    >= count
            });
            if ready || Instant::now() >= deadline {
                return ready;
            }
            thread::sleep(PORT_POLL);
        }
    }

    /// Removes every active device insert, restoring defaults, stream targets, and links.
    pub(super) fn remove_all_device_inserts(&mut self) {
        let devices: Vec<NodeId> = self.device_inserts.keys().copied().collect();
        for device in devices {
            self.remove_device_insert(device);
        }
    }

    /// Moves traffic back to the device (best effort) and destroys its insert.
    fn remove_device_insert(&mut self, device: NodeId) {
        let Some(entry) = self.device_inserts.remove(&device) else {
            return;
        };
        drop(self.tx.send(PwCommand::ClearVolumeMirror {
            insert: entry.insert,
            device,
        }));
        self.move_traffic(
            &entry,
            &Endpoint {
                id: entry.insert,
                name: &entry.insert_name,
            },
            &Endpoint {
                id: device,
                name: &entry.device_name,
            },
        );
        if let Err(err) = self.destroy_virtual_node(entry.insert) {
            warn!(device = %entry.device_name, error = %err, "failed to destroy device insert");
        }
    }

    /// Re-points the default, stream targets, and client links from `from` to `to` (best
    /// effort: failures are logged, never fatal).
    fn move_traffic(&mut self, entry: &DeviceInsert, from: &Endpoint<'_>, to: &Endpoint<'_>) {
        let Ok(raw) = self.raw_snapshot() else {
            return;
        };
        let current_default = match entry.kind {
            VirtualNodeKind::Sink => raw.default_sink,
            VirtualNodeKind::Source => raw.default_source,
        };
        if current_default == Some(from.id) {
            let node_name = to.name.to_owned();
            let kind = entry.kind;
            if let Err(err) = self.send_cmd(|reply| PwCommand::SetDefaultNode {
                kind,
                node_name,
                reply,
            }) {
                warn!(target = to.name, error = %err, "failed to move default to device FX target");
            }
        }

        let from_id = from.id.0.to_string();
        let streams: Vec<NodeId> = raw
            .nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.target_object.as_deref(),
                    Some(target) if target == from.name || target == from_id
                )
            })
            .map(|n| n.id)
            .collect();
        for stream_node in streams {
            let target_object = Some(to.name.to_owned());
            if let Err(err) = self.send_cmd(|reply| PwCommand::SetTargetObject {
                stream_node,
                target_object,
                reply,
            }) {
                warn!(stream = stream_node.0, error = %err, "failed to retarget stream");
            }
        }

        // Re-snapshot after `SetTargetObject` because it drops stale `klangd`-owned links for
        // retargeted streams; `client_links` must only move links that still exist.
        let Ok(after_targets) = self.raw_snapshot() else {
            return;
        };
        if after_targets.node(to.id).is_none() {
            return;
        }
        // The insert's own DSP filter talks to the device directly; leave that hop alone.
        let internal = self.inserts.get(&entry.insert).copied();
        let moves = client_links(&after_targets, entry.side(), from.id, to.id, internal);
        debug!(
            from = from.name,
            to = to.name,
            links = moves.len(),
            "moving device traffic"
        );
        for (link, to_port) in moves {
            let (output_node, input_node, pair) = match entry.side() {
                PortDirection::Input => (link.1, to.id, (link.2, to_port)),
                PortDirection::Output => (to.id, link.1, (to_port, link.2)),
            };
            let created = self.send_cmd(|reply| PwCommand::LinkPorts {
                output_node,
                input_node,
                existing_ids: Vec::new(),
                pairs: vec![pair],
                reply,
            });
            match created {
                Ok(_) => {
                    if let Err(err) = self.destroy_link(link.0) {
                        warn!(link = link.0.0, error = %err, "failed to remove moved link");
                    }
                }
                Err(err) => warn!(link = link.0.0, error = %err, "failed to move link"),
            }
        }
    }
}

/// A link to move: `(link, peer node, peer port)`.
type ClientLink = (LinkId, NodeId, PortId);

/// Links between clients and `from`'s `side`, each paired with the matching port on `to`
/// (same channel as the port it used on `from`, else `to`'s first port on that side).
fn client_links(
    raw: &GraphSnapshot,
    side: PortDirection,
    from: NodeId,
    to: NodeId,
    internal: Option<NodeId>,
) -> Vec<(ClientLink, PortId)> {
    let to_ports: Vec<_> = raw
        .ports
        .iter()
        .filter(|p| p.node_id == to && p.direction == side)
        .collect();
    raw.links
        .iter()
        .filter_map(|l| {
            let (own_node, own_port, peer_node, peer_port) = match side {
                PortDirection::Input => (l.input_node, l.input_port, l.output_node, l.output_port),
                PortDirection::Output => (l.output_node, l.output_port, l.input_node, l.input_port),
            };
            if own_node != from || peer_node == to || Some(peer_node) == internal {
                return None;
            }
            let channel = raw
                .ports
                .iter()
                .find(|p| p.id == own_port)
                .and_then(|p| p.channel.as_deref());
            let target = to_ports
                .iter()
                .find(|p| p.channel.as_deref() == channel)
                .or_else(|| to_ports.first())?;
            Some(((l.id, peer_node, peer_port), target.id))
        })
        .collect()
}
