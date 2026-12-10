//! Live PipeWire backend running on a dedicated `MainLoop` thread (`pipewire-rs`).
//!
//! All `pipewire-rs` FFI proxies stay confined to the PipeWire thread. Callers interact
//! safely via a `pipewire::channel` command queue and a shared [`GraphSnapshot`] lock.
//!
//! WirePlumber coexistence:
//! - Virtual nodes are null-audio-sink adapters created with `klang.managed = "true"` and
//!   `node.passive = "true"`, so WirePlumber can route to them and make them defaults.
//! - Each virtual node also gets a hidden real-time `pw_filter` DSP insert (see `filter`) with
//!   no `media.class`, linked in by Klang and folded into the virtual node by `view`.
//! - App routing writes `target.object` on PipeWire's `default` `Metadata` object so
//!   WirePlumber honors Klang's routing instead of re-linking streams behind our back.
//! - Default sink/source selection writes `default.configured.audio.sink` /
//!   `default.configured.audio.source` on the `default` `Metadata` object.

mod bindings;
mod commands;
mod device;
mod filter;
mod parse;
mod pod;
mod state;
mod thread;
mod view;

use self::filter::XrunTracker;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock, mpsc};
use std::thread::{self as std_thread, JoinHandle};
use std::time::Duration;

use pipewire as pw;
use tracing::{debug, warn};

use self::device::DeviceInsert;
use self::view::{InsertMap, fold_devices, fold_inserts};
use crate::error::{PwError, Result};
use crate::model::{
    GraphSnapshot, LinkId, NodeId, PortId, VirtualNodeKind, VirtualNodeSpec, validate_gain_db,
};
use crate::{AudioProcessor, PipeWireBackend};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) enum PwCommand {
    CreateVirtualNode {
        spec: VirtualNodeSpec,
        reply: mpsc::Sender<Result<NodeId>>,
    },
    CreateFilterNode {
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
    SetClock {
        sample_rate: Option<u32>,
        quantum: Option<u32>,
        reply: mpsc::Sender<Result<()>>,
    },
    SetDeviceProfile {
        device_id: NodeId,
        profile_index: u32,
        reply: mpsc::Sender<Result<()>>,
    },
    SetNodeVolume {
        node_id: NodeId,
        gain_db: Option<f32>,
        muted: Option<bool>,
        reply: mpsc::Sender<Result<()>>,
    },
    CreateDspInsert {
        virtual_id: NodeId,
        spec: VirtualNodeSpec,
        reply: mpsc::Sender<Result<NodeId>>,
    },
    AttachProcessor {
        node_id: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
        reply: mpsc::Sender<Result<()>>,
    },
    AttachPassiveTap {
        device_id: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
        reply: mpsc::Sender<Result<()>>,
    },
    SetVolumeMirror {
        insert: NodeId,
        device: NodeId,
    },
    ClearVolumeMirror {
        insert: NodeId,
        device: NodeId,
    },
    Shutdown,
}

/// Live connection to a running PipeWire daemon.
pub struct LivePipeWire {
    tx: pw::channel::Sender<PwCommand>,
    graph: Arc<RwLock<GraphSnapshot>>,
    xruns: Arc<XrunTracker>,
    observed_rate: Arc<AtomicU32>,
    /// Hidden DSP insert filter of each virtual node (see `view`).
    inserts: InsertMap,
    /// Device FX inserts by hardware device node ID (see `device`).
    device_inserts: HashMap<NodeId, DeviceInsert>,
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
        Self::connect_with_wake(None)
    }

    /// Connects to the local PipeWire daemon and invokes `graph_wake` (non-blocking) whenever
    /// external PipeWire graph, volume, default-node, or clock changes occur.
    ///
    /// # Errors
    /// Returns [`PwError::Backend`] if PipeWire is unavailable or connection fails.
    pub fn connect_with_wake(graph_wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Result<Self> {
        let graph = Arc::new(RwLock::new(GraphSnapshot {
            sample_rate: 48_000,
            quantum: 256,
            default_sink: None,
            default_source: None,
            nodes: Vec::new(),
            ports: Vec::new(),
            links: Vec::new(),
            devices: Vec::new(),
        }));
        let xruns = Arc::new(XrunTracker::new());
        let observed_rate = Arc::new(AtomicU32::new(0));
        let (pw_tx, pw_rx) = pw::channel::channel::<PwCommand>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let graph_bg = Arc::clone(&graph);
        let xruns_bg = Arc::clone(&xruns);
        let observed_rate_bg = Arc::clone(&observed_rate);

        let handle = std_thread::Builder::new()
            .name("klang-pw".to_owned())
            .spawn(move || {
                thread::run_pw_thread(
                    pw_rx,
                    &graph_bg,
                    ready_tx,
                    graph_wake,
                    xruns_bg,
                    observed_rate_bg,
                );
            })
            .map_err(|err| PwError::Backend(err.to_string()))?;

        match ready_rx.recv_timeout(COMMAND_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                tx: pw_tx,
                inserts: InsertMap::new(),
                device_inserts: HashMap::new(),
                graph,
                xruns,
                observed_rate,
                thread: Some(handle),
            }),
            Ok(Err(err)) => {
                drop(handle.join());
                Err(err)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                drop(pw_tx.send(PwCommand::Shutdown));
                drop(handle.join());
                Err(PwError::Backend(
                    "timed out waiting for PipeWire initial registry sync".to_owned(),
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(handle.join());
                Err(PwError::Backend(
                    "PipeWire thread exited before ready".to_owned(),
                ))
            }
        }
    }

    fn raw_snapshot(&self) -> Result<GraphSnapshot> {
        let mut snap = self
            .graph
            .read()
            .map(|guard| guard.clone())
            .map_err(|_err| PwError::Backend("PipeWire graph lock poisoned".to_owned()))?;
        let observed = self.observed_rate.load(Ordering::Relaxed);
        if observed > 0 {
            snap.sample_rate = observed;
        }
        Ok(snap)
    }

    /// Creates the hidden DSP insert for virtual node `id`. The PipeWire thread links it in by
    /// channel (after a sink's monitor, in front of a source's input) as ports register.
    fn create_dsp_insert(&mut self, id: NodeId, spec: &VirtualNodeSpec) -> Result<()> {
        let spec_owned = spec.clone();
        let filter_id = self.send_cmd(|reply| PwCommand::CreateDspInsert {
            virtual_id: id,
            spec: spec_owned,
            reply,
        })?;
        self.inserts.insert(id, filter_id);
        Ok(())
    }

    fn send_cmd<T>(&self, build: impl FnOnce(mpsc::Sender<Result<T>>) -> PwCommand) -> Result<T> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(build(reply))
            .map_err(|_err| PwError::Backend("PipeWire thread disconnected".to_owned()))?;
        rx.recv_timeout(COMMAND_TIMEOUT).map_err(|err| match err {
            mpsc::RecvTimeoutError::Timeout => {
                PwError::Backend("PipeWire command timed out".to_owned())
            }
            mpsc::RecvTimeoutError::Disconnected => {
                PwError::Backend("PipeWire thread dropped reply".to_owned())
            }
        })?
    }

    fn link_validated_pairs(
        &self,
        snap: &GraphSnapshot,
        output_node: NodeId,
        input_node: NodeId,
        pairs: Vec<(PortId, PortId)>,
    ) -> Result<Vec<LinkId>> {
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
        // Presented ports may belong to a hidden insert: link the nodes that own them.
        let raw = self.raw_snapshot()?;
        let owner = |port: PortId, fallback: NodeId| {
            raw.ports
                .iter()
                .find(|p| p.id == port)
                .map_or(fallback, |p| p.node_id)
        };
        let (real_output, real_input) = missing_pairs
            .first()
            .map_or((output_node, input_node), |&(out_port, in_port)| {
                (owner(out_port, output_node), owner(in_port, input_node))
            });
        self.send_cmd(|reply| PwCommand::LinkPorts {
            output_node: real_output,
            input_node: real_input,
            existing_ids,
            pairs: missing_pairs,
            reply,
        })
    }
}

impl Drop for LivePipeWire {
    fn drop(&mut self) {
        self.remove_all_device_inserts();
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
        let mut view = fold_inserts(&self.raw_snapshot()?, &self.inserts);
        fold_devices(&mut view, &self.device_folds());
        Ok(view)
    }

    fn create_virtual_node(&mut self, spec: &VirtualNodeSpec) -> Result<NodeId> {
        spec.validate()?;
        let spec_owned = spec.clone();
        let id = self.send_cmd(|reply| PwCommand::CreateVirtualNode {
            spec: spec_owned,
            reply,
        })?;
        // Without its insert the node still routes audio, just without inline DSP.
        if let Err(err) = self.create_dsp_insert(id, spec) {
            warn!(node = id.0, error = %err, "virtual node created without a DSP insert");
        }
        Ok(id)
    }

    fn create_filter_node(&mut self, spec: &VirtualNodeSpec) -> Result<NodeId> {
        spec.validate()?;
        let spec_owned = spec.clone();
        self.send_cmd(|reply| PwCommand::CreateFilterNode {
            spec: spec_owned,
            reply,
        })
    }

    fn destroy_virtual_node(&mut self, id: NodeId) -> Result<()> {
        self.inserts.remove(&id);
        self.send_cmd(|reply| PwCommand::DestroyVirtualNode { id, reply })
    }

    fn link_nodes(&mut self, output_node: NodeId, input_node: NodeId) -> Result<Vec<LinkId>> {
        let snap = self.snapshot()?;
        let pairs = snap.validated_link_pairs(output_node, input_node)?;
        self.link_validated_pairs(&snap, output_node, input_node, pairs)
    }

    fn link_ports(
        &mut self,
        output_node: NodeId,
        input_node: NodeId,
        pairs: &[(PortId, PortId)],
    ) -> Result<Vec<LinkId>> {
        let snap = self.snapshot()?;
        let validated = snap.validate_explicit_port_pairs(output_node, input_node, pairs)?;
        self.link_validated_pairs(&snap, output_node, input_node, validated)
    }

    fn set_clock(&mut self, sample_rate: Option<u32>, quantum: Option<u32>) -> Result<()> {
        self.send_cmd(|reply| PwCommand::SetClock {
            sample_rate,
            quantum,
            reply,
        })
    }

    fn set_device_profile(&mut self, device_id: NodeId, profile_index: u32) -> Result<()> {
        self.send_cmd(|reply| PwCommand::SetDeviceProfile {
            device_id,
            profile_index,
            reply,
        })
    }

    fn xrun_count(&self) -> u64 {
        self.xruns.count()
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
        // A device with FX is reached through its insert.
        let target_owned =
            target_object.map(|name| self.insert_name_for(name).unwrap_or(name).to_owned());
        self.send_cmd(|reply| PwCommand::SetTargetObject {
            stream_node,
            target_object: target_owned,
            reply,
        })
    }

    fn set_default_node(&mut self, kind: VirtualNodeKind, node_id: NodeId) -> Result<()> {
        let snap = self.snapshot()?;
        let node = snap.validate_default_node(kind, node_id)?;
        let node_name = self
            .insert_name_of(node_id)
            .map_or_else(|| node.name.clone(), ToOwned::to_owned);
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
        validate_gain_db(gain_db)?;
        self.send_cmd(|reply| PwCommand::SetNodeVolume {
            node_id,
            gain_db,
            muted,
            reply,
        })
    }

    fn attach_audio_processor(
        &mut self,
        node_id: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        self.send_cmd(|reply| PwCommand::AttachProcessor {
            node_id,
            processor,
            reply,
        })
    }

    fn attach_device_processor(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        self.attach_device(device, processor)
    }

    fn attach_passive_tap(
        &mut self,
        device: NodeId,
        processor: Option<Box<dyn AudioProcessor>>,
    ) -> Result<()> {
        self.send_cmd(|reply| PwCommand::AttachPassiveTap {
            device_id: device,
            processor,
            reply,
        })
    }
}
