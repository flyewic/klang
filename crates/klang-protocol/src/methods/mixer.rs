//! RPC payloads for the `mixer.*` namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{Decibels, Pan, ToggleAction};

/// Parameters for `mixer.set_gain`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetGainParams {
    /// Target virtual node logical ID or PipeWire node ID string.
    pub target: String,
    /// Desired gain in dB (subject to safety ceiling).
    pub gain_db: Decibels,
}

/// Parameters for `mixer.set_pan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetPanParams {
    /// Target virtual node logical ID.
    pub target: String,
    /// Stereo balance pan in `[-1.0, 1.0]`.
    pub pan: Pan,
}

/// Parameters for `mixer.set_mute`, `mixer.set_solo`, and `mixer.set_mono`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToggleTargetParams {
    /// Target virtual node logical ID or PipeWire node ID string.
    pub target: String,
    /// Enable, disable, or toggle state.
    pub action: ToggleAction,
}

/// Parameters for `mixer.set_send`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetSendParams {
    /// Source virtual node logical ID.
    pub source: String,
    /// Destination output/bus identifier.
    pub destination: String,
    /// Enable, disable, or toggle the send.
    pub action: ToggleAction,
    /// Optional send gain in dB (defaults to unity `0.0 dB` when enabling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<Decibels>,
}
