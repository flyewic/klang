//! Authoritative in-memory state and bounded undo/redo history for `klang-engine`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use klang_config::ProfileConfig;
use klang_protocol::{
    ClientSource, Decibels, DspSlot, HistoryEntry, NodeId, PatchbayRule, Revision, RoutingRule,
    VirtualNodeInfo,
};

/// Window within which repeated edits to the same parameter from the same client coalesce.
pub(crate) const COALESCE_WINDOW: Duration = Duration::from_millis(300);

/// Recorded PipeWire stream routing override paired with the stream's `node.name`
/// so undo/rollback does not touch an unrelated stream that reused an old PipeWire ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamTargetRecord {
    /// PipeWire `node.name` of the stream when the override was recorded.
    pub node_name: String,
    /// `target.object` value (`None` clears the override).
    pub target: Option<String>,
}

/// Authoritative mutable state managed by `klangd` and reconciled with PipeWire.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineState {
    /// Active profile name, if loaded or saved.
    pub active_profile: Option<String>,
    /// Ordered Klang-managed virtual sinks and sources.
    pub virtual_nodes: Vec<VirtualNodeInfo>,
    /// Persistent application auto-routing rules.
    pub rules: Vec<RoutingRule>,
    /// Persistent port-to-port patchbay connection rules.
    pub patchbay_rules: Vec<PatchbayRule>,
    /// PipeWire `target.object` overrides touched by a transaction (populated on history snapshots).
    pub stream_targets: BTreeMap<NodeId, StreamTargetRecord>,
    /// `(gain_db, muted)` state for non-virtual PipeWire nodes touched by a transaction.
    pub hardware_volumes: BTreeMap<NodeId, (Decibels, bool)>,
    /// PipeWire links (`(output_node_name, input_node_name)`) touching Klang virtual nodes.
    pub virtual_links: Vec<(String, String)>,
    /// Inline DSP chains on hardware sinks and sources (device FX), keyed by `node.name`.
    /// Entries are never empty; a device without effects has no entry.
    pub device_chains: BTreeMap<String, Vec<DspSlot>>,
    /// Per-node stored B chain snapshots for `dsp.ab.{store,swap,clear}`, keyed by target string.
    pub ab_chains: BTreeMap<String, Vec<DspSlot>>,
    /// Active manual stream moves (`route.assign_app` with `remember = false`), keyed by stream
    /// `NodeId` and storing `node.name` to guard against recycled PipeWire node IDs.
    /// `apply_routing_rules` skips these streams until they exit or a matching rule changes.
    pub manual_stream_overrides: BTreeMap<NodeId, String>,
}

/// Optional profile file mutation paired with an [`UndoRecord`] so `profile.delete` is undoable.
#[derive(Debug, Clone)]
pub(crate) enum ProfileDiskOp {
    /// A profile TOML file was deleted from disk and can be restored on undo.
    Deleted {
        name: String,
        config: Box<ProfileConfig>,
    },
}

/// One undoable transaction in `klangd`'s unified timeline.
#[derive(Debug, Clone)]
pub(crate) struct UndoRecord {
    pub(crate) entry: HistoryEntry,
    pub(crate) before: Arc<EngineState>,
    pub(crate) after: Arc<EngineState>,
    pub(crate) coalesce_key: Option<String>,
    pub(crate) committed_at: Instant,
    pub(crate) disk_op: Option<ProfileDiskOp>,
    pub(crate) recorded_during_lease: bool,
}

/// Bounded undo/redo ring buffer shared across all connected clients.
#[derive(Debug)]
pub(crate) struct HistoryStack {
    undo: VecDeque<UndoRecord>,
    redo: Vec<UndoRecord>,
    limit: usize,
}

impl HistoryStack {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            limit: limit.max(1),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal history record constructor capturing before/after state and optional disk op"
    )]
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "history record carries the lease tag alongside before/after state"
    )]
    pub(crate) fn record(
        &mut self,
        revision: Revision,
        source: ClientSource,
        label: String,
        before: EngineState,
        after: EngineState,
        coalesce_key: Option<String>,
        disk_op: Option<ProfileDiskOp>,
        recorded_during_lease: bool,
    ) -> HistoryEntry {
        let now = Instant::now();
        let entry = HistoryEntry {
            revision,
            source,
            label,
            timestamp_ms: unix_timestamp_ms(),
        };

        self.redo.clear();

        if disk_op.is_none()
            && let Some(key) = &coalesce_key
            && let Some(last) = self.undo.back_mut()
            && last.disk_op.is_none()
            && last.entry.source == source
            && last.entry.revision.next() == revision
            && last.recorded_during_lease == recorded_during_lease
            && last.coalesce_key.as_deref() == Some(key.as_str())
            && now.duration_since(last.committed_at) <= COALESCE_WINDOW
        {
            last.entry = entry.clone();
            last.after = Arc::new(after);
            last.committed_at = now;
            return entry;
        }

        // Reuse the previous record's `after` Arc when states match, halving retained history
        // memory across consecutive transactions.
        let before_arc = self
            .undo
            .back()
            .filter(|last| *last.after == before)
            .map_or_else(|| Arc::new(before), |last| Arc::clone(&last.after));

        if self.undo.len() >= self.limit {
            self.undo.pop_front();
        }
        self.undo.push_back(UndoRecord {
            entry: entry.clone(),
            before: before_arc,
            after: Arc::new(after),
            coalesce_key,
            committed_at: now,
            disk_op,
            recorded_during_lease,
        });
        entry
    }

    pub(crate) fn pop_undo(&mut self) -> Option<UndoRecord> {
        self.undo.pop_back()
    }

    pub(crate) fn push_redo(&mut self, record: UndoRecord) {
        self.redo.push(record);
    }

    pub(crate) fn pop_redo(&mut self) -> Option<UndoRecord> {
        self.redo.pop()
    }

    pub(crate) fn push_undo(&mut self, record: UndoRecord) {
        if self.undo.len() >= self.limit {
            self.undo.pop_front();
        }
        self.undo.push_back(record);
    }

    /// Updates the maximum history depth and trims existing undo/redo entries to fit.
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        while self.undo.len() > self.limit {
            self.undo.pop_front();
        }
        if self.redo.len() > self.limit {
            let excess = self.redo.len() - self.limit;
            drop(self.redo.drain(..excess));
        }
    }

    /// Drops undo/redo entries recorded while an external profile lease was active so undoing
    /// after a lease release cannot restore the leased profile state without a lease.
    pub(crate) fn prune_during_lease(&mut self) {
        self.undo.retain(|record| !record.recorded_during_lease);
        self.redo.retain(|record| !record.recorded_during_lease);
    }

    pub(crate) fn entries(&self) -> Vec<HistoryEntry> {
        self.undo
            .iter()
            .chain(self.redo.iter().rev())
            .map(|r| r.entry.clone())
            .collect()
    }
}

fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
