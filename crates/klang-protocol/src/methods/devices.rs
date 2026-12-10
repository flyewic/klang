//! RPC payloads for the `devices.*` namespace (per-device hardware bindings, aliases, fallbacks).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::dsp::DspSlot;
use crate::types::{NodeId, VirtualNodeKind};

/// Live status and configuration for one hardware device binding (`[devices.<alias>]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceBindingInfo {
    /// Logical alias slug (e.g. `"headset"`, `"speakers"`).
    pub alias: String,
    /// Optional direction filter (`sink` or `source`) to disambiguate dual-direction hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<VirtualNodeKind>,
    /// Optional case-insensitive glob matching PipeWire `node.name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `device.serial`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_serial: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `api.bluez5.address`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth_address: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `node.description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Ordered fallback aliases or PipeWire `node.name`s used when this device is unplugged.
    #[serde(default)]
    pub fallback: Vec<String>,
    /// Per-device inline DSP chain applied across all profiles when matched.
    #[serde(default)]
    pub dsp_chain: Vec<DspSlot>,
    /// Live PipeWire node ID directly matching this binding, if currently connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_node_id: Option<NodeId>,
    /// Live PipeWire `node.name` directly matching this binding, if currently connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_node_name: Option<String>,
    /// Effective live PipeWire node ID after following `fallback` targets if disconnected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_node_id: Option<NodeId>,
    /// Effective live PipeWire `node.name` after following `fallback` targets if disconnected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_node_name: Option<String>,
    /// Whether `resolved_node_id` came from a fallback device because the primary is unplugged.
    pub using_fallback: bool,
}

/// Parameters for `devices.set`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetDeviceBindingParams {
    /// Logical alias slug (e.g. `"headset"`, `"speakers"`).
    pub alias: String,
    /// Optional direction filter (`sink` or `source`) to disambiguate dual-direction hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<VirtualNodeKind>,
    /// Optional case-insensitive glob matching PipeWire `node.name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `device.serial`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_serial: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `api.bluez5.address`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth_address: Option<String>,
    /// Optional case-insensitive glob matching PipeWire `node.description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Ordered fallback aliases or PipeWire `node.name`s used when this device is unplugged.
    #[serde(default)]
    pub fallback: Vec<String>,
    /// Optional per-device inline DSP chain applied across all profiles. When omitted (`None`),
    /// preserves any existing `dsp_chain` configured for `alias`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsp_chain: Option<Vec<DspSlot>>,
}

/// Parameters for `devices.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RemoveDeviceBindingParams {
    /// Logical alias slug to remove.
    pub alias: String,
}

/// One selectable hardware card profile reported by PipeWire (`SPA_PARAM_EnumProfile`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CardProfileInfo {
    /// PipeWire profile index passed to `devices.profiles.set`.
    pub index: u32,
    /// Stable profile name (e.g. `"output:analog-stereo"`, `"pro-audio"`, `"off"`).
    pub name: String,
    /// Human-readable profile description.
    pub description: String,
    /// Whether PipeWire reports this profile as available.
    pub available: bool,
}

/// Hardware audio card (`Audio/Device`) and its selectable PipeWire profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AudioDeviceProfilesInfo {
    /// PipeWire global object ID of the audio device.
    pub device_id: NodeId,
    /// Stable `device.name` (e.g. `"alsa_card.pci-0000_00_1f.3"`).
    pub name: String,
    /// Human-readable device description.
    pub description: String,
    /// Currently active profile index, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_index: Option<u32>,
    /// Available hardware profiles on this device.
    #[serde(default)]
    pub profiles: Vec<CardProfileInfo>,
}

/// Parameters for `devices.profiles.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetDeviceProfileParams {
    /// PipeWire global object ID of the target audio device.
    pub device_id: NodeId,
    /// Profile index to activate.
    pub profile_index: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_binding_wire_types_json_roundtrip() {
        let params = SetDeviceBindingParams {
            alias: "headset".to_owned(),
            kind: Some(VirtualNodeKind::Sink),
            node_name: Some("bluez_output.*".to_owned()),
            device_serial: None,
            bluetooth_address: Some("AA:BB:CC:DD:EE:FF".to_owned()),
            description: None,
            fallback: vec!["speakers".to_owned()],
            dsp_chain: None,
        };
        let encoded = serde_json::to_string(&params).unwrap();
        assert_eq!(
            serde_json::from_str::<SetDeviceBindingParams>(&encoded).unwrap(),
            params
        );
    }
}
