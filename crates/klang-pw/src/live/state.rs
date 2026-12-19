//! Thread-local proxy and pending-operation state owned by the PipeWire main-loop thread.

use std::collections::HashMap;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::device::{Device, DeviceListener};
use pw::link::Link;
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node, NodeListener};
use pw::proxy::ProxyListener;
use pw::spa::utils::result::AsyncSeq;

use super::filter::{LiveFilter, XrunTracker};
use crate::error::{PwError, Result};
use crate::model::{GraphSnapshot, LinkId, NodeId, PortId, VirtualNodeKind};

/// Grace window during which a newly mirrored FX insert's pre-mirror default `Props` (e.g.
/// initial `0.0 dB` from `enum_params`) are suppressed instead of being forwarded to the hardware
/// sink.
pub(super) const MIRROR_INIT_WINDOW: Duration = Duration::from_millis(500);

/// Pending volume/mute echo state for a mirrored PipeWire node.
#[derive(Debug, Clone, Copy)]
pub(super) struct MirrorEcho {
    pub(super) gain_db: Option<f32>,
    pub(super) muted: Option<bool>,
    pub(super) initial_sync_until: Option<Instant>,
}

impl MirrorEcho {
    pub(super) fn initial_sync(gain_db: Option<f32>, muted: Option<bool>, now: Instant) -> Self {
        Self {
            gain_db,
            muted,
            initial_sync_until: Some(now + MIRROR_INIT_WINDOW),
        }
    }

    /// Evaluates an incoming `(gain_db, muted)` update against this expected echo.
    ///
    /// Returns `(suppress_forward, clear_entry)`:
    /// - Matching echo -> `(true, true)`
    /// - Pre-mirror null-sink default (`0.0 dB`, unmuted) during `initial_sync_until` ->
    ///   `(true, false)` (drop stale startup `enum_params` reply without dropping live user edits)
    /// - Any other update -> `(false, true)`
    pub(super) fn evaluate(
        self,
        gain_db: Option<f32>,
        muted: Option<bool>,
        now: Instant,
    ) -> (bool, bool) {
        let gain_matches = match (self.gain_db, gain_db) {
            (Some(e), Some(g)) => (e - g).abs() <= 0.05,
            (None, _) => true,
            (Some(_), None) => false,
        };
        let mute_matches = match (self.muted, muted) {
            (Some(e), Some(m)) => e == m,
            (None, _) => true,
            (Some(_), None) => false,
        };
        let is_pre_mirror_default =
            gain_db.is_none_or(|g| g.abs() <= 0.05) && muted.is_none_or(|m| !m);
        if gain_matches && mute_matches {
            (true, true)
        } else if is_pre_mirror_default && self.initial_sync_until.is_some_and(|until| now < until)
        {
            (true, false)
        } else {
            (false, true)
        }
    }

    /// Creates a forwarded-write echo while preserving any still-active `initial_sync_until`
    /// window on `existing`.
    pub(super) fn forwarded_preserving(
        gain_db: Option<f32>,
        muted: Option<bool>,
        existing: Option<&Self>,
        now: Instant,
    ) -> Self {
        let initial_sync_until = existing
            .and_then(|e| e.initial_sync_until)
            .filter(|&until| now < until);
        Self {
            gain_db,
            muted,
            initial_sync_until,
        }
    }
}

/// PipeWire Device Route metadata for a hardware node managed by WirePlumber routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NodeRouteInfo {
    /// Parent `Audio/Device` PipeWire global ID (`device.id`).
    pub(super) device_id: NodeId,
    /// Card profile device index (`card.profile.device`).
    pub(super) card_profile_device: i32,
    /// Number of routes exposed on this node (`device.routes`).
    pub(super) device_routes: u32,
}

pub(super) struct BoundNode {
    pub(super) node: Node,
    pub(super) _listener: NodeListener,
    pub(super) route_info: Option<NodeRouteInfo>,
}

/// Active PipeWire Device Route state tracked per `card.profile.device`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ActiveRoute {
    pub(super) index: i32,
    pub(super) gain_db: Option<f32>,
    pub(super) muted: Option<bool>,
}

pub(super) struct BoundDevice {
    pub(super) device: Device,
    pub(super) _listener: DeviceListener,
    /// Active routes mapped by `SPA_PARAM_ROUTE_device` (`card.profile.device`).
    pub(super) active_routes: HashMap<i32, ActiveRoute>,
}

pub(super) struct ManagedNode {
    pub(super) _node: Node,
    pub(super) _listener: ProxyListener,
}

pub(super) struct PendingVirtualNode {
    pub(super) node: Node,
    pub(super) listener: ProxyListener,
    pub(super) expected_ports: usize,
    pub(super) reply: Option<mpsc::Sender<Result<NodeId>>>,
}

pub(super) struct AwaitingNode {
    pub(super) global_id: NodeId,
    pub(super) expected_ports: usize,
    pub(super) sync_seq: Option<AsyncSeq>,
    pub(super) synced: bool,
    /// Hidden nodes (DSP inserts, no `media.class`) never appear in `GraphSnapshot::nodes`;
    /// only their ports are awaited.
    pub(super) hidden: bool,
    pub(super) reply: mpsc::Sender<Result<NodeId>>,
}

/// Wiring of a registered passive input-only telemetry tap to its hardware device.
pub(super) struct PassiveTapWiring {
    pub(super) tap_node_id: NodeId,
    /// Internal link proxies by `(device_out_port, tap_in_port)`.
    pub(super) links: HashMap<(PortId, PortId), ManagedLink>,
}

/// A registered DSP insert and the internal links Klang keeps between it and its virtual node.
pub(super) struct InsertWiring {
    pub(super) filter_id: NodeId,
    pub(super) kind: VirtualNodeKind,
    /// Internal link proxies by `(output port, input port)`.
    pub(super) links: HashMap<(PortId, PortId), ManagedLink>,
}

impl InsertWiring {
    /// `(output node, input node)` of the internal hop: sink monitor into the filter, or the
    /// filter into the source input.
    pub(super) fn hop(&self, virtual_id: NodeId) -> (NodeId, NodeId) {
        match self.kind {
            VirtualNodeKind::Sink => (virtual_id, self.filter_id),
            VirtualNodeKind::Source => (self.filter_id, virtual_id),
        }
    }
}

pub(super) struct ManagedLink {
    pub(super) _link: Link,
    pub(super) _listener: ProxyListener,
}

pub(super) struct PendingLinkBatch {
    pub(super) sync_seq: AsyncSeq,
    pub(super) existing_ids: Vec<LinkId>,
    pub(super) proxy_ids: Vec<u32>,
    pub(super) resolved_ids: HashMap<u32, LinkId>,
    pub(super) error: Option<String>,
    pub(super) reply: mpsc::Sender<Result<Vec<LinkId>>>,
}

#[derive(Default)]
pub(super) struct MetadataState {
    pub(super) target_objects: HashMap<u32, String>,
    pub(super) default_sink_name: Option<String>,
    pub(super) configured_sink_name: Option<String>,
    pub(super) default_source_name: Option<String>,
    pub(super) configured_source_name: Option<String>,
}

impl MetadataState {
    pub(super) fn resolve_defaults(&self, guard: &mut GraphSnapshot) {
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

pub(super) struct LiveProxies {
    pub(super) managed_nodes: HashMap<NodeId, ManagedNode>,
    pub(super) pending_nodes: HashMap<u32, PendingVirtualNode>,
    /// DSP insert filters by their virtual node's ID.
    pub(super) filters: HashMap<NodeId, LiveFilter>,
    /// Passive input-only telemetry taps by hardware device node ID.
    pub(super) passive_taps: HashMap<NodeId, LiveFilter>,
    /// Wiring and internal links for each registered passive telemetry tap, by hardware device ID.
    pub(super) passive_tap_wiring: HashMap<NodeId, PassiveTapWiring>,
    /// Insert filters connecting but not yet registered, by their virtual node's ID.
    pub(super) pending_filters: HashMap<NodeId, LiveFilter>,
    /// Failed insert filters, dropped at the next command (never inside their own callback).
    pub(super) retired_filters: Vec<LiveFilter>,
    /// Wiring of each registered insert, by its virtual node's ID.
    pub(super) insert_wiring: HashMap<NodeId, InsertWiring>,
    pub(super) awaiting_nodes: Vec<AwaitingNode>,
    pub(super) bound_nodes: HashMap<NodeId, BoundNode>,
    pub(super) bound_devices: HashMap<NodeId, BoundDevice>,
    /// Bidirectional volume/mute mirror pairs (sink Device FX insert <-> hardware sink).
    pub(super) volume_mirrors: HashMap<NodeId, NodeId>,
    /// Last `(gain_db, muted)` written to each mirrored node so late PipeWire Props echoes and
    /// pre-mirror initial defaults are ignored instead of reverting hardware volumes.
    pub(super) mirror_echo: HashMap<NodeId, MirrorEcho>,
    pub(super) links: HashMap<LinkId, ManagedLink>,
    pub(super) pending_links: HashMap<u32, ManagedLink>,
    pub(super) pending_link_batches: Vec<PendingLinkBatch>,
    pub(super) default_metadata: Option<(Metadata, MetadataListener)>,
    pub(super) settings_metadata: Option<(Metadata, MetadataListener)>,
    pub(super) metadata_state: MetadataState,
    pub(super) ready_tx: Option<mpsc::Sender<Result<()>>>,
    pub(super) ready_seq: Option<AsyncSeq>,
    pub(super) pending_syncs: Vec<(AsyncSeq, mpsc::Sender<Result<()>>)>,
    /// Optional wake callback fired whenever PipeWire mutates the live graph.
    pub(super) graph_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Shared cumulative xrun tracker deduplicated across live `pw_filter` RT callbacks.
    pub(super) xruns: Arc<XrunTracker>,
    /// Latest graph clock sample rate observed from `spa_io_position.clock.rate` in RT callbacks
    /// (0 until first cycle; captures `allowed-rates` switches that settings metadata misses).
    pub(super) observed_rate: Arc<AtomicU32>,
}

impl LiveProxies {
    pub(super) fn new(
        ready_tx: mpsc::Sender<Result<()>>,
        graph_wake: Option<Arc<dyn Fn() + Send + Sync>>,
        xruns: Arc<XrunTracker>,
        observed_rate: Arc<AtomicU32>,
    ) -> Self {
        Self {
            managed_nodes: HashMap::new(),
            pending_nodes: HashMap::new(),
            filters: HashMap::new(),
            passive_taps: HashMap::new(),
            passive_tap_wiring: HashMap::new(),
            pending_filters: HashMap::new(),
            retired_filters: Vec::new(),
            insert_wiring: HashMap::new(),
            awaiting_nodes: Vec::new(),
            bound_nodes: HashMap::new(),
            bound_devices: HashMap::new(),
            volume_mirrors: HashMap::new(),
            mirror_echo: HashMap::new(),
            links: HashMap::new(),
            pending_links: HashMap::new(),
            pending_link_batches: Vec::new(),
            default_metadata: None,
            settings_metadata: None,
            metadata_state: MetadataState::default(),
            ready_tx: Some(ready_tx),
            ready_seq: None,
            pending_syncs: Vec::new(),
            graph_wake,
            xruns,
            observed_rate,
        }
    }

    pub(super) fn notify_graph_changed(&self) {
        if self.ready_tx.is_none()
            && let Some(ref wake) = self.graph_wake
        {
            wake();
        }
    }

    pub(super) fn fail_all_pending(&mut self, msg: &str) {
        if let Some(tx) = self.ready_tx.take() {
            drop(tx.send(Err(PwError::Backend(msg.to_owned()))));
        }
        for (_, mut pending) in self.pending_nodes.drain() {
            if let Some(tx) = pending.reply.take() {
                drop(tx.send(Err(PwError::Backend(msg.to_owned()))));
            }
        }
        for awaiting in self.awaiting_nodes.drain(..) {
            drop(awaiting.reply.send(Err(PwError::Backend(msg.to_owned()))));
        }
        for (_, reply) in self.pending_syncs.drain(..) {
            drop(reply.send(Err(PwError::Backend(msg.to_owned()))));
        }
        for batch in self.pending_link_batches.drain(..) {
            for proxy_id in &batch.proxy_ids {
                self.pending_links.remove(proxy_id);
            }
            drop(batch.reply.send(Err(PwError::Backend(msg.to_owned()))));
        }
    }

    /// Clears all proxies and returns owned `LiveFilter`s so the caller drops them *after*
    /// releasing the `RefCell` borrow on `LiveProxies` (avoids re-entrant borrow panics if
    /// `pw_filter_destroy` invokes `on_state_changed`).
    pub(super) fn clear_all(&mut self) -> Vec<LiveFilter> {
        self.pending_syncs.clear();
        self.pending_link_batches.clear();
        self.pending_links.clear();
        self.links.clear();
        self.awaiting_nodes.clear();
        self.pending_nodes.clear();
        self.managed_nodes.clear();
        self.insert_wiring.clear();
        self.passive_tap_wiring.clear();
        self.volume_mirrors.clear();
        self.mirror_echo.clear();
        self.bound_nodes.clear();
        self.bound_devices.clear();
        self.default_metadata = None;
        self.settings_metadata = None;

        let mut filters_to_drop = Vec::new();
        filters_to_drop.extend(self.pending_filters.drain().map(|(_, f)| f));
        filters_to_drop.append(&mut self.retired_filters);
        filters_to_drop.extend(self.filters.drain().map(|(_, f)| f));
        filters_to_drop.extend(self.passive_taps.drain().map(|(_, f)| f));
        filters_to_drop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_echo_suppresses_pre_mirror_default_during_initial_sync_window() {
        let now = Instant::now();
        let echo = MirrorEcho::initial_sync(Some(-6.0), Some(false), now);

        // Pre-mirror default 0.0 dB arriving before the -6.0 dB echo must be suppressed without
        // clearing the guard.
        assert_eq!(
            echo.evaluate(Some(0.0), Some(false), now + Duration::from_millis(20)),
            (true, false)
        );

        // A genuine user edit (non-default value) during the window forwards immediately.
        assert_eq!(
            echo.evaluate(Some(-12.0), Some(false), now + Duration::from_millis(25)),
            (false, true)
        );

        // Forwarding a newer hardware volume preserves the active initial-sync window.
        let updated = MirrorEcho::forwarded_preserving(
            Some(-9.0),
            Some(false),
            Some(&echo),
            now + Duration::from_millis(30),
        );
        assert_eq!(
            updated.evaluate(Some(0.0), Some(false), now + Duration::from_millis(35)),
            (true, false)
        );

        // Matching -6.0 dB echo clears the guard and suppresses re-forwarding.
        assert_eq!(
            echo.evaluate(Some(-6.0), Some(false), now + Duration::from_millis(40)),
            (true, true)
        );

        // After the init window expires, even 0.0 dB forwards normally.
        assert_eq!(
            echo.evaluate(
                Some(0.0),
                Some(false),
                now + MIRROR_INIT_WINDOW + Duration::from_millis(10)
            ),
            (false, true)
        );
    }

    #[test]
    fn mirror_echo_forwarded_allows_immediate_non_matching_updates() {
        let now = Instant::now();
        let echo = MirrorEcho::forwarded_preserving(Some(-6.0), Some(false), None, now);
        assert_eq!(echo.evaluate(Some(-6.0), Some(false), now), (true, true));
        assert_eq!(echo.evaluate(Some(-3.0), Some(false), now), (false, true));
    }
}
