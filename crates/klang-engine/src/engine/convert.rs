//! Pure conversion, serialization, and error-mapping helpers for `KlangEngine`.

use std::collections::HashMap;

use klang_config::{ConfigError, DspSlotConfig};
use klang_protocol::{
    ClientSource, Decibels, DspEffectParams, DspSlot, EventNotification, EventTopic, LinkInfo,
    NodeId, NodeInfo, NodeKind, Revision, RpcError, RpcErrorCode, ToggleAction, VirtualNodeKind,
};
use klang_pw::{
    MediaClass, NodeId as PwNodeId, PortDirection as PwPortDirection, PwError,
    VirtualNodeKind as PwVirtualKind,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(super) fn dsp_slot_to_config(slot: &DspSlot) -> Result<DspSlotConfig, RpcError> {
    let value = toml::Value::try_from(&slot.effect)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
    let toml::Value::Table(mut params) = value else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "DSP effect did not serialize to a TOML table",
        ));
    };
    let Some(toml::Value::String(effect)) = params.remove("type") else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "DSP effect missing type discriminator",
        ));
    };
    Ok(DspSlotConfig {
        slot_id: slot.slot_id.clone(),
        effect,
        bypassed: slot.bypassed,
        params,
    })
}

pub(super) fn dsp_slot_from_config(cfg: &DspSlotConfig) -> Result<DspSlot, RpcError> {
    let mut table = cfg.params.clone();
    table.insert("type".to_owned(), toml::Value::String(cfg.effect.clone()));
    let effect: DspEffectParams = toml::Value::Table(table).try_into().map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("invalid DSP slot {:?} ({}): {err}", cfg.slot_id, cfg.effect),
        )
    })?;
    Ok(DspSlot {
        slot_id: cfg.slot_id.clone(),
        bypassed: cfg.bypassed,
        effect,
    })
}

pub(super) fn virtual_pw_name(kind: VirtualNodeKind, id: &str) -> String {
    match kind {
        VirtualNodeKind::Sink => format!("klang.sink.{id}"),
        VirtualNodeKind::Source => format!("klang.source.{id}"),
    }
}

pub(super) const fn convert_virtual_kind(kind: VirtualNodeKind) -> PwVirtualKind {
    match kind {
        VirtualNodeKind::Sink => PwVirtualKind::Sink,
        VirtualNodeKind::Source => PwVirtualKind::Source,
    }
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "applies ToggleAction to a single boolean flag"
)]
pub(super) const fn apply_toggle(current: bool, action: ToggleAction) -> bool {
    match action {
        ToggleAction::Enable => true,
        ToggleAction::Disable => false,
        ToggleAction::Toggle => !current,
    }
}

pub(super) fn build_port_counts(ports: &[klang_pw::PwPort]) -> HashMap<PwNodeId, (usize, usize)> {
    let mut counts: HashMap<PwNodeId, (usize, usize)> = HashMap::new();
    for port in ports {
        let entry = counts.entry(port.node_id).or_insert((0, 0));
        match port.direction {
            PwPortDirection::Input => entry.0 += 1,
            PwPortDirection::Output => entry.1 += 1,
        }
    }
    counts
}

pub(super) fn convert_node(
    n: &klang_pw::PwNode,
    port_counts: &HashMap<PwNodeId, (usize, usize)>,
) -> NodeInfo {
    let (in_count, out_count) = port_counts.get(&n.id).copied().unwrap_or((0, 0));
    let max_ports = in_count.max(out_count);
    let channels = if max_ports == 0 {
        2
    } else {
        u16::try_from(max_ports).unwrap_or(u16::MAX)
    };
    NodeInfo {
        id: NodeId(n.id.0),
        name: n.name.clone(),
        label: n.description.clone(),
        kind: match n.media_class {
            MediaClass::AudioSink => NodeKind::Sink,
            MediaClass::AudioSource => NodeKind::Source,
            MediaClass::VirtualSink => NodeKind::VirtualSink,
            MediaClass::VirtualSource => NodeKind::VirtualSource,
            MediaClass::StreamOutputAudio => NodeKind::StreamOut,
            MediaClass::StreamInputAudio => NodeKind::StreamIn,
        },
        klang_managed: n.klang_managed,
        gain_db: Decibels::new(n.gain_db).unwrap_or(Decibels::ZERO),
        muted: n.muted,
        channels,
    }
}

pub(super) const fn convert_link(l: &klang_pw::PwLink) -> LinkInfo {
    LinkInfo {
        id: klang_protocol::LinkId(l.id.0),
        output_node: NodeId(l.output_node.0),
        output_port: klang_protocol::PortId(l.output_port.0),
        input_node: NodeId(l.input_node.0),
        input_port: klang_protocol::PortId(l.input_port.0),
    }
}

pub(super) fn make_event(
    revision: Revision,
    topic: EventTopic,
    source: ClientSource,
    payload: Value,
) -> EventNotification {
    EventNotification {
        revision,
        topic,
        source,
        payload,
    }
}

pub(super) fn to_json_value<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))
}

pub(super) fn to_ok<T: Serialize>(
    value: &T,
    events: Vec<EventNotification>,
) -> Result<(Value, Vec<EventNotification>), RpcError> {
    Ok((to_json_value(value)?, events))
}

pub(super) fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|err| RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()))
}

pub(super) fn parse_optional_params<T: DeserializeOwned + Default>(
    params: Value,
) -> Result<T, RpcError> {
    if params.is_null() {
        Ok(T::default())
    } else {
        parse_params(params)
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as Result::map_err callback"
)]
pub(super) fn map_pw_err(err: PwError) -> RpcError {
    match err {
        PwError::UnknownNode(_) | PwError::UnknownPort(_) | PwError::UnknownLink(_) => {
            RpcError::new(RpcErrorCode::NOT_FOUND, err.to_string())
        }
        PwError::DuplicateVirtualNode(_)
        | PwError::NotKlangManaged(_)
        | PwError::IncompatiblePorts { .. }
        | PwError::InvalidSpec(_) => RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string()),
        PwError::Backend(_) => RpcError::new(RpcErrorCode::PIPEWIRE_UNAVAILABLE, err.to_string()),
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as Result::map_err callback"
)]
pub(super) fn map_cfg_err(err: ConfigError) -> RpcError {
    match err {
        ConfigError::NotFound { .. } => RpcError::new(RpcErrorCode::NOT_FOUND, err.to_string()),
        ConfigError::InvalidName { .. }
        | ConfigError::Validation(_)
        | ConfigError::ReadOnly { .. } => {
            RpcError::new(RpcErrorCode::INVALID_PARAMS, err.to_string())
        }
        ConfigError::Io { .. } | ConfigError::Parse { .. } | ConfigError::Serialize(_) => {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string())
        }
    }
}
