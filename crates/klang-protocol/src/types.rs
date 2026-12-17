//! Strongly-typed domain identifiers, units, and shared enums.

use std::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ProtocolError, Result};

/// PipeWire node identifier.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct NodeId(pub u32);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// PipeWire port identifier.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct PortId(pub u32);

impl fmt::Display for PortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// PipeWire link identifier.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct LinkId(pub u32);

impl fmt::Display for LinkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Monotonically increasing authoritative state revision owned by `klangd`.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct Revision(pub u64);

impl Revision {
    /// Returns the next revision number (`self + 1`).
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Audio gain or level measured in decibels (`dB`), guaranteed finite.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f32", into = "f32")]
pub struct Decibels(f32);

impl Decibels {
    /// Unity gain (`0.0 dB`).
    pub const ZERO: Self = Self(0.0);
    /// Default safety ceiling (`+12.0 dB`).
    pub const DEFAULT_MAX_GAIN: Self = Self(12.0);
    /// Hard daemon gain ceiling (`+18.0 dB`).
    pub const HARD_MAX_GAIN: Self = Self(18.0);
    /// Silence floor (`-120.0 dB`).
    pub const MIN_FLOOR: Self = Self(-120.0);

    /// Creates a [`Decibels`] value after verifying it is finite.
    ///
    /// # Errors
    /// Returns [`ProtocolError::InvalidValue`] if `value` is NaN or infinite.
    pub fn new(value: f32) -> Result<Self> {
        if !value.is_finite() {
            return Err(ProtocolError::InvalidValue {
                field: "decibels",
                reason: format!("expected finite f32, got {value}"),
            });
        }
        Ok(Self(value))
    }

    /// Returns the underlying `f32` value in dB.
    pub const fn get(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for Decibels {
    type Error = ProtocolError;

    fn try_from(value: f32) -> Result<Self> {
        Self::new(value)
    }
}

impl From<Decibels> for f32 {
    fn from(value: Decibels) -> Self {
        value.0
    }
}

impl fmt::Display for Decibels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:+.1} dB", self.0)
    }
}

/// Stereo balance pan in the closed range `[-1.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct Pan(f32);

impl JsonSchema for Pan {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("Pan")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "number",
            "minimum": -1.0,
            "maximum": 1.0,
            "description": "Stereo balance pan in the closed range [-1.0, 1.0]."
        })
    }
}

impl Pan {
    /// Centered stereo pan (`0.0`).
    pub const CENTER: Self = Self(0.0);

    /// Creates a [`Pan`] value after verifying it is finite and in `[-1.0, 1.0]`.
    ///
    /// # Errors
    /// Returns [`ProtocolError::InvalidValue`] if `value` is NaN, infinite, or outside `[-1.0, 1.0]`.
    pub fn new(value: f32) -> Result<Self> {
        if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
            return Err(ProtocolError::InvalidValue {
                field: "pan",
                reason: format!("expected finite value in [-1.0, 1.0], got {value}"),
            });
        }
        Ok(Self(value))
    }

    /// Returns the underlying `f32` pan value.
    pub const fn get(self) -> f32 {
        self.0
    }
}

impl TryFrom<f32> for Pan {
    type Error = ProtocolError;

    fn try_from(value: f32) -> Result<Self> {
        Self::new(value)
    }
}

impl From<Pan> for f32 {
    fn from(value: Pan) -> Self {
        value.0
    }
}

/// Client attribution tag recorded in `klangd` undo history and push events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientSource {
    /// `klang` CLI invocation.
    Cli,
    /// AI coding agent (e.g. via `klang --skill`).
    Agent,
    /// `klang-gui` desktop frontend.
    Gui,
    /// External hardware/network control surface (`klang-control`).
    Control,
    /// Third-party script or integration.
    Script,
    /// Internal daemon reconciliation or auto-routing.
    Internal,
}

/// High-level classification of a PipeWire node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// Hardware playback sink (e.g. headphones, speakers).
    Sink,
    /// Hardware capture source (e.g. microphone, line-in).
    Source,
    /// Application playback stream (`Stream/Output/Audio`).
    StreamOut,
    /// Application capture stream (`Stream/Input/Audio`).
    StreamIn,
    /// Klang-managed virtual sink.
    VirtualSink,
    /// Klang-managed virtual source.
    VirtualSource,
}

/// Kind of Klang-managed virtual device to create.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VirtualNodeKind {
    /// Virtual sink accepting application playback streams.
    Sink,
    /// Virtual source feeding processed audio to capture apps (e.g. Discord, OBS).
    Source,
}

/// Port signal direction in the PipeWire graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PortDirection {
    /// Audio input port.
    Input,
    /// Audio output port.
    Output,
}

/// Stream property matched by persistent auto-routing rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatchField {
    /// Matches `application.process.binary`.
    Binary,
    /// Matches `application.name`.
    AppName,
    /// Matches `media.role`.
    MediaRole,
}

/// Explicit state action for mute/solo/mono/bypass controls (avoids bare `bool` params).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToggleAction {
    /// Enable the state.
    Enable,
    /// Disable the state.
    Disable,
    /// Flip the current state.
    Toggle,
}

/// Subscription topics for `events.subscribe` / `events.unsubscribe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventTopic {
    /// PipeWire graph nodes, ports, and links changed.
    Graph,
    /// Klang virtual sinks/sources changed.
    Virtual,
    /// Application routing or rules changed.
    Route,
    /// Mixer gain/pan/mute/solo/sends changed.
    Mixer,
    /// Inline DSP chains or presets changed.
    Dsp,
    /// Active profile or profile list changed.
    Profile,
    /// Undo/redo history changed.
    History,
    /// Audio engine status (rate, quantum, xruns) changed.
    Status,
    /// MIDI devices, bindings, learn state, or live input changed.
    Midi,
    /// Registered external services or capabilities changed.
    Services,
}

impl EventTopic {
    /// All defined event subscription topics in canonical order.
    pub const ALL: &'static [Self] = &[
        Self::Graph,
        Self::Virtual,
        Self::Route,
        Self::Mixer,
        Self::Dsp,
        Self::Profile,
        Self::History,
        Self::Status,
        Self::Midi,
        Self::Services,
    ];

    /// Returns the canonical wire-format `snake_case` name for this topic.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Graph => "graph",
            Self::Virtual => "virtual",
            Self::Route => "route",
            Self::Mixer => "mixer",
            Self::Dsp => "dsp",
            Self::Profile => "profile",
            Self::History => "history",
            Self::Status => "status",
            Self::Midi => "midi",
            Self::Services => "services",
        }
    }
}

/// Returns the default runtime directory for Klang sockets (`$XDG_RUNTIME_DIR/klang`).
///
/// When `XDG_RUNTIME_DIR` is unset, falls back to a per-user directory under `/tmp`
/// (`klang-<user>-<uid>`) so shared `/tmp` collisions cannot cross users.
pub fn default_runtime_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("klang");
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_owned());
    PathBuf::from("/tmp").join(fallback_runtime_dir_name(&user, current_uid()))
}

fn current_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata("/proc/self").ok().map(|m| m.uid())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn fallback_runtime_dir_name(user: &str, uid: Option<u32>) -> String {
    let sanitized: String = user
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    let suffix = if sanitized.is_empty() {
        "user"
    } else {
        sanitized.as_str()
    };
    let uid = uid.map_or_else(|| "unknown".to_owned(), |uid| uid.to_string());
    format!("klang-{suffix}-{uid}")
}

/// Returns the default path for the NDJSON JSON-RPC 2.0 control socket.
pub fn default_control_socket_path() -> PathBuf {
    default_runtime_dir().join("control.sock")
}

/// Returns the default path for the binary telemetry socket.
pub fn default_telemetry_socket_path() -> PathBuf {
    default_runtime_dir().join("telemetry.sock")
}

fn resolve_socket_path(cli: Option<PathBuf>, env_key: &str, default: fn() -> PathBuf) -> PathBuf {
    cli.filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os(env_key)
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        })
        .unwrap_or_else(default)
}

/// Resolves the `control.sock` path from an explicit CLI override, `$KLANG_CONTROL_SOCKET`,
/// or [`default_control_socket_path`].
pub fn resolve_control_socket_path(cli: Option<PathBuf>) -> PathBuf {
    resolve_socket_path(cli, "KLANG_CONTROL_SOCKET", default_control_socket_path)
}

/// Resolves the `telemetry.sock` path from an explicit CLI override, `$KLANG_TELEMETRY_SOCKET`,
/// or [`default_telemetry_socket_path`].
pub fn resolve_telemetry_socket_path(cli: Option<PathBuf>) -> PathBuf {
    resolve_socket_path(cli, "KLANG_TELEMETRY_SOCKET", default_telemetry_socket_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decibels_rejects_non_finite() {
        assert!(Decibels::new(f32::NAN).is_err());
        assert!(Decibels::new(f32::INFINITY).is_err());
        assert!(Decibels::new(f32::NEG_INFINITY).is_err());
        assert_eq!(Decibels::new(-6.5).unwrap().get(), -6.5);
    }

    #[test]
    fn pan_enforces_unit_range() {
        assert!(Pan::new(-1.0).is_ok());
        assert!(Pan::new(0.0).is_ok());
        assert!(Pan::new(1.0).is_ok());
        assert!(Pan::new(-1.01).is_err());
        assert!(Pan::new(1.01).is_err());
        assert!(Pan::new(f32::NAN).is_err());
    }

    #[test]
    fn revision_increments_monotonically() {
        let rev = Revision::default();
        assert_eq!(rev, Revision(0));
        assert_eq!(rev.next(), Revision(1));
    }

    #[test]
    fn fallback_runtime_dir_name_sanitizes_user_and_includes_uid() {
        assert_eq!(
            fallback_runtime_dir_name("alice", Some(1000)),
            "klang-alice-1000"
        );
        assert_eq!(
            fallback_runtime_dir_name("bad/user name", Some(42)),
            "klang-badusername-42"
        );
        assert_eq!(fallback_runtime_dir_name("", Some(7)), "klang-user-7");
        assert_eq!(fallback_runtime_dir_name("bob", None), "klang-bob-unknown");
    }

    #[test]
    fn event_topic_all_matches_serde_wire_names() {
        for &topic in EventTopic::ALL {
            let encoded = serde_json::to_string(&topic).unwrap();
            assert_eq!(encoded, format!("\"{}\"", topic.as_str()));
        }
    }

    #[test]
    fn resolve_socket_path_prefers_cli_over_default() {
        let explicit = PathBuf::from("/tmp/custom-control.sock");
        assert_eq!(
            resolve_control_socket_path(Some(explicit.clone())),
            explicit
        );
        let explicit_tel = PathBuf::from("/tmp/custom-telemetry.sock");
        assert_eq!(
            resolve_telemetry_socket_path(Some(explicit_tel.clone())),
            explicit_tel
        );
    }
}
