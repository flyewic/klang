//! Authoritative in-memory state and bounded undo/redo history for `klang-engine`.

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use klang_protocol::{ClientSource, HistoryEntry, Revision, RoutingRule, VirtualNodeInfo};

/// Window within which repeated edits to the same parameter from the same client coalesce.
pub(crate) const COALESCE_WINDOW: Duration = Duration::from_millis(300);

/// Authoritative mutable state managed by `klangd` and reconciled with PipeWire.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineState {
    /// Active profile name, if loaded or saved.
    pub active_profile: Option<String>,
    /// Ordered Klang-managed virtual sinks and sources.
    pub virtual_nodes: Vec<VirtualNodeInfo>,
    /// Persistent application auto-routing rules.
    pub rules: Vec<RoutingRule>,
}

/// One undoable transaction in `klangd`'s unified timeline.
#[derive(Debug, Clone)]
pub(crate) struct UndoRecord {
    pub(crate) entry: HistoryEntry,
    pub(crate) before: EngineState,
    pub(crate) after: EngineState,
    pub(crate) coalesce_key: Option<String>,
    pub(crate) committed_at: Instant,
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

    pub(crate) fn record(
        &mut self,
        revision: Revision,
        source: ClientSource,
        label: String,
        before: EngineState,
        after: EngineState,
        coalesce_key: Option<String>,
    ) -> HistoryEntry {
        let now = Instant::now();
        let entry = HistoryEntry {
            revision,
            source,
            label,
            timestamp_ms: unix_timestamp_ms(),
        };

        self.redo.clear();

        if let Some(key) = &coalesce_key
            && let Some(last) = self.undo.back_mut()
            && last.entry.source == source
            && last.coalesce_key.as_deref() == Some(key.as_str())
            && now.duration_since(last.committed_at) <= COALESCE_WINDOW
        {
            last.entry = entry.clone();
            last.after = after;
            last.committed_at = now;
            return entry;
        }

        if self.undo.len() >= self.limit {
            self.undo.pop_front();
        }
        self.undo.push_back(UndoRecord {
            entry: entry.clone(),
            before,
            after,
            coalesce_key,
            committed_at: now,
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

    pub(crate) fn entries(&self) -> Vec<HistoryEntry> {
        self.undo.iter().map(|r| r.entry.clone()).collect()
    }
}

fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
