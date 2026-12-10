//! RPC payloads for the `profile.*`, `history.*`, and `events.*` namespaces.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{ClientSource, EventTopic, Revision};

// ---------------------------------------------------------------------------
// profile.*
// ---------------------------------------------------------------------------

/// Summary of a saved topology profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileSummary {
    /// Profile name (stem of `<name>.toml`).
    pub name: String,
    /// Whether this profile is currently active.
    pub active: bool,
}

/// Parameters for `profile.load`, `profile.save`, and `profile.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileNameParams {
    /// Profile name.
    pub name: String,
}

/// Parameters for `profile.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateProfileParams {
    /// New profile name (slug, stem of `<name>.toml`). Fails if a profile with this name exists.
    pub name: String,
    /// When `true` (default), copies the current live topology into the new profile; when `false`,
    /// starts with an empty topology.
    #[serde(default = "default_true")]
    pub copy_current: bool,
    /// When `true` (default), immediately switches to and activates the newly created profile.
    #[serde(default = "default_true")]
    pub load: bool,
}

const fn default_true() -> bool {
    true
}

/// Default TTL in seconds for `profile.leases.acquire` / `profile.leases.heartbeat`.
pub const DEFAULT_PROFILE_LEASE_TTL_SECS: u64 = 60;
/// Minimum allowed TTL in seconds for a profile override lease.
pub const MIN_PROFILE_LEASE_TTL_SECS: u64 = 5;
/// Maximum allowed TTL in seconds for a profile override lease.
pub const MAX_PROFILE_LEASE_TTL_SECS: u64 = 3_600;

/// Parameters for `profile.leases.acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AcquireProfileLeaseParams {
    /// Target saved profile name to activate while this lease is held.
    pub profile: String,
    /// Human-readable lease owner identifier (e.g. `"gamemode"`, `"mpris"`).
    pub owner: String,
    /// Priority for resolving overlapping leases (higher wins; ties broken by newest).
    #[serde(default)]
    pub priority: i32,
    /// Lease TTL in seconds (`5..=3600`, defaults to `60`). Must be renewed via heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// Parameters for `profile.leases.heartbeat` and `profile.leases.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileLeaseTokenParams {
    /// Opaque lease token returned by `profile.leases.acquire`.
    pub token: String,
    /// Optional replacement TTL in seconds when renewing via `profile.leases.heartbeat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// Active profile override lease returned by `profile.leases.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProfileLeaseInfo {
    /// Opaque lease token used for `heartbeat` and `release`.
    pub token: String,
    /// Profile name requested by this lease.
    pub profile: String,
    /// Owner identifier that acquired this lease.
    pub owner: String,
    /// Priority used to resolve overlapping leases.
    pub priority: i32,
    /// Configured TTL in seconds.
    pub ttl_secs: u64,
    /// Whether this lease is currently the winning (active) profile override.
    pub active: bool,
}

// ---------------------------------------------------------------------------
// history.*
// ---------------------------------------------------------------------------

/// One operation inside a `history.batch` atomic transaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchOperation {
    /// RPC method name (e.g. `"mixer.set_gain"`, `"dsp.add_effect"`).
    pub method: String,
    /// Method parameters object.
    #[serde(default)]
    pub params: Value,
}

/// Parameters for `history.batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Human-readable transaction label stored in undo history.
    pub label: String,
    /// Optional optimistic concurrency guard; fails with `REVISION_CONFLICT` if mismatched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Revision>,
    /// Ordered list of mutating operations executed atomically.
    pub operations: Vec<BatchOperation>,
}

/// Parameters for `history.undo` and `history.redo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UndoRedoParams {
    /// Number of transactions to undo or redo (defaults to `1`).
    #[serde(default = "default_one")]
    pub count: usize,
}

const fn default_one() -> usize {
    1
}

/// Metadata for a single transaction in `klangd`'s undo/redo timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryEntry {
    /// Authoritative revision produced by this transaction.
    pub revision: Revision,
    /// Client that initiated this transaction.
    pub source: ClientSource,
    /// Human-readable transaction label.
    pub label: String,
    /// Unix timestamp in milliseconds when committed.
    pub timestamp_ms: u64,
}

// ---------------------------------------------------------------------------
// events.*
// ---------------------------------------------------------------------------

/// Parameters for `events.subscribe` and `events.unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscribeParams {
    /// Topics to subscribe to or unsubscribe from.
    pub topics: Vec<EventTopic>,
}

/// Push delta payload delivered inside `events.notify` notifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventNotification {
    /// Authoritative revision after the change.
    pub revision: Revision,
    /// Event topic category.
    pub topic: EventTopic,
    /// Client that triggered this change.
    pub source: ClientSource,
    /// Structured delta payload specific to `topic`.
    pub payload: Value,
}
