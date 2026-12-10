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

pub(super) fn dsp_effect_to_table(
    effect: &DspEffectParams,
) -> Result<(String, toml::Table), RpcError> {
    let value = toml::Value::try_from(effect)
        .map_err(|err| RpcError::new(RpcErrorCode::INTERNAL_ERROR, err.to_string()))?;
    let toml::Value::Table(mut params) = value else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "DSP effect did not serialize to a TOML table",
        ));
    };
    let Some(toml::Value::String(kind)) = params.remove("type") else {
        return Err(RpcError::new(
            RpcErrorCode::INTERNAL_ERROR,
            "DSP effect missing type discriminator",
        ));
    };
    Ok((kind, params))
}

#[expect(
    clippy::too_many_lines,
    reason = "validates parameter ranges across all built-in and external DspEffectParams variants"
)]
pub(super) fn validate_dsp_effect(effect: &DspEffectParams) -> Result<(), RpcError> {
    let bad = |msg: &str| RpcError::new(RpcErrorCode::INVALID_PARAMS, msg);
    match effect {
        DspEffectParams::ParametricEq { bands, .. } => {
            for band in bands {
                if !band.freq_hz.is_finite() || band.freq_hz <= 0.0 {
                    return Err(bad(
                        "parametric_eq band freq_hz must be finite and positive",
                    ));
                }
                if !band.q.is_finite() || band.q <= 0.0 {
                    return Err(bad("parametric_eq band q must be finite and positive"));
                }
            }
        }
        DspEffectParams::NoiseSuppression { vad_threshold, mix } => {
            if !vad_threshold.is_finite() || !(0.0..=1.0).contains(vad_threshold) {
                return Err(bad("noise_suppression vad_threshold must be in [0.0, 1.0]"));
            }
            if !mix.is_finite() || !(0.0..=1.0).contains(mix) {
                return Err(bad("noise_suppression mix must be in [0.0, 1.0]"));
            }
        }
        DspEffectParams::NoiseGate {
            ratio,
            attack_ms,
            hold_ms,
            release_ms,
            ..
        } => {
            if !ratio.is_finite() || *ratio < 1.0 {
                return Err(bad("noise_gate ratio must be finite and >= 1.0"));
            }
            if !attack_ms.is_finite()
                || *attack_ms < 0.0
                || !hold_ms.is_finite()
                || *hold_ms < 0.0
                || !release_ms.is_finite()
                || *release_ms < 0.0
            {
                return Err(bad("noise_gate time parameters must be finite and >= 0.0"));
            }
        }
        DspEffectParams::Compressor {
            ratio,
            knee_db,
            attack_ms,
            release_ms,
            ..
        } => {
            if !ratio.is_finite() || *ratio < 1.0 {
                return Err(bad("compressor ratio must be finite and >= 1.0"));
            }
            if !knee_db.is_finite()
                || *knee_db < 0.0
                || !attack_ms.is_finite()
                || *attack_ms < 0.0
                || !release_ms.is_finite()
                || *release_ms < 0.0
            {
                return Err(bad(
                    "compressor knee_db/attack_ms/release_ms must be finite and >= 0.0",
                ));
            }
        }
        DspEffectParams::Limiter { release_ms, .. } => {
            if !release_ms.is_finite() || *release_ms < 0.0 {
                return Err(bad("limiter release_ms must be finite and >= 0.0"));
            }
        }
        DspEffectParams::DeEsser {
            freq_hz,
            ratio,
            max_reduction_db,
            ..
        } => {
            if !freq_hz.is_finite() || *freq_hz <= 0.0 {
                return Err(bad("de_esser freq_hz must be finite and positive"));
            }
            if !ratio.is_finite() || *ratio < 1.0 {
                return Err(bad("de_esser ratio must be finite and >= 1.0"));
            }
            if !max_reduction_db.is_finite() || *max_reduction_db < 0.0 {
                return Err(bad("de_esser max_reduction_db must be finite and >= 0.0"));
            }
        }
        DspEffectParams::Crossfeed { fcut_hz, feed_db } => {
            if !fcut_hz.is_finite() || !(300.0..=2_000.0).contains(fcut_hz) {
                return Err(bad("crossfeed fcut_hz must be finite and in 300..=2000"));
            }
            if !feed_db.is_finite() || !(1.0..=15.0).contains(feed_db) {
                return Err(bad("crossfeed feed_db must be finite and in 1.0..=15.0"));
            }
        }
        DspEffectParams::StereoTools { width, .. } => {
            if !width.is_finite() || !(0.0..=2.0).contains(width) {
                return Err(bad("stereo_tools width must be finite and in 0.0..=2.0"));
            }
        }
        DspEffectParams::SignalGenerator {
            freq_hz, level_db, ..
        } => {
            if !freq_hz.is_finite() || !(20.0..=20_000.0).contains(freq_hz) {
                return Err(bad(
                    "signal_generator freq_hz must be finite and in 20..=20000",
                ));
            }
            if !(-60.0..=-3.0).contains(&level_db.get()) {
                return Err(bad("signal_generator level_db must be in -60.0..=-3.0"));
            }
        }
        DspEffectParams::Loudness {
            target_lufs,
            max_boost_db,
        } => {
            if !target_lufs.is_finite() || !(-36.0..=-6.0).contains(target_lufs) {
                return Err(bad(
                    "loudness target_lufs must be finite and in -36.0..=-6.0",
                ));
            }
            if !max_boost_db.is_finite() || !(0.0..=18.0).contains(max_boost_db) {
                return Err(bad(
                    "loudness max_boost_db must be finite and in 0.0..=18.0",
                ));
            }
        }
        DspEffectParams::MultibandCompressor {
            low_crossover_hz,
            high_crossover_hz,
            threshold_db,
            ratio,
            makeup_db,
        } => {
            if !low_crossover_hz.is_finite() || !(60.0..=1_000.0).contains(low_crossover_hz) {
                return Err(bad(
                    "multiband_compressor low_crossover_hz must be finite and in 60..=1000",
                ));
            }
            if !high_crossover_hz.is_finite() || !(1_000.0..=12_000.0).contains(high_crossover_hz) {
                return Err(bad(
                    "multiband_compressor high_crossover_hz must be finite and in 1000..=12000",
                ));
            }
            if *low_crossover_hz >= *high_crossover_hz {
                return Err(bad(
                    "multiband_compressor low_crossover_hz must be strictly less than high_crossover_hz",
                ));
            }
            if !(-60.0..=0.0).contains(&threshold_db.get()) {
                return Err(bad(
                    "multiband_compressor threshold_db must be in -60.0..=0.0",
                ));
            }
            if !ratio.is_finite() || !(1.0..=20.0).contains(ratio) {
                return Err(bad(
                    "multiband_compressor ratio must be finite and in 1.0..=20.0",
                ));
            }
            if !(-12.0..=24.0).contains(&makeup_db.get()) {
                return Err(bad(
                    "multiband_compressor makeup_db must be in -12.0..=24.0",
                ));
            }
        }
        DspEffectParams::Convolver {
            ir_path,
            gain_db,
            mix,
        } => {
            if !ir_path.trim().is_empty() {
                klang_effects::ConvolverEffect::validate_ir_file(ir_path)
                    .map_err(|err| bad(&err))?;
            }
            if !(-24.0..=24.0).contains(&gain_db.get()) {
                return Err(bad("convolver gain_db must be in -24.0..=24.0"));
            }
            if !mix.is_finite() || !(0.0..=1.0).contains(mix) {
                return Err(bad("convolver mix must be finite and in 0.0..=1.0"));
            }
        }
        DspEffectParams::SidechainDucker {
            key_target,
            threshold_db,
            reduction_db,
            attack_ms,
            release_ms,
        } => {
            if key_target.trim().is_empty() {
                return Err(bad("sidechain_ducker key_target must not be empty"));
            }
            if !(-60.0..=0.0).contains(&threshold_db.get()) {
                return Err(bad("sidechain_ducker threshold_db must be in -60.0..=0.0"));
            }
            if !(-48.0..=0.0).contains(&reduction_db.get()) {
                return Err(bad("sidechain_ducker reduction_db must be in -48.0..=0.0"));
            }
            if !attack_ms.is_finite() || !(1.0..=200.0).contains(attack_ms) {
                return Err(bad(
                    "sidechain_ducker attack_ms must be finite and in 1.0..=200.0",
                ));
            }
            if !release_ms.is_finite() || !(20.0..=2_000.0).contains(release_ms) {
                return Err(bad(
                    "sidechain_ducker release_ms must be finite and in 20.0..=2000.0",
                ));
            }
        }
        DspEffectParams::Crossover {
            crossover_hz,
            low_gain_db,
            high_gain_db,
            ..
        } => {
            if !crossover_hz.is_finite() || !(40.0..=16_000.0).contains(crossover_hz) {
                return Err(bad(
                    "crossover crossover_hz must be finite and in 40.0..=16000.0",
                ));
            }
            if !(-24.0..=12.0).contains(&low_gain_db.get()) {
                return Err(bad("crossover low_gain_db must be in -24.0..=12.0"));
            }
            if !(-24.0..=12.0).contains(&high_gain_db.get()) {
                return Err(bad("crossover high_gain_db must be in -24.0..=12.0"));
            }
        }
        DspEffectParams::External {
            plugin_id,
            format,
            parameters,
            state_blob_b64,
        } => validate_external_effect(plugin_id, *format, parameters, state_blob_b64.as_deref())?,
    }
    Ok(())
}

fn validate_external_effect(
    plugin_id: &str,
    format: klang_protocol::DspPluginFormat,
    parameters: &std::collections::BTreeMap<String, f32>,
    state_blob_b64: Option<&str>,
) -> Result<(), RpcError> {
    let bad = |msg: &str| RpcError::new(RpcErrorCode::INVALID_PARAMS, msg);
    if plugin_id.trim().is_empty() {
        return Err(bad("external plugin_id must not be empty"));
    }
    if format == klang_protocol::DspPluginFormat::Lv2 && plugin_id.starts_with("clap:") {
        return Err(bad("lv2 plugin_id must not use the clap: prefix"));
    }
    if parameters.len() > 256 {
        return Err(bad("external plugin parameters exceed maximum of 256 keys"));
    }
    if parameters.values().any(|v| !v.is_finite()) {
        return Err(bad("external plugin parameters must be finite numbers"));
    }
    if let Some(blob) = state_blob_b64 {
        if blob.len() > 256 * 1024 {
            return Err(bad("external state_blob_b64 exceeds 256 KiB limit"));
        }
        if !is_valid_base64(blob) {
            return Err(bad("external state_blob_b64 is not valid base64"));
        }
    }
    Ok(())
}

fn is_valid_base64(input: &str) -> bool {
    let mut non_ws_len = 0_usize;
    let mut pad_count = 0_usize;
    for b in input.bytes() {
        if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
            continue;
        }
        if b == b'=' {
            pad_count += 1;
            if pad_count > 2 {
                return false;
            }
        } else {
            if pad_count > 0 {
                return false;
            }
            if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')) {
                return false;
            }
        }
        non_ws_len += 1;
    }
    non_ws_len.is_multiple_of(4)
}

pub(super) fn dsp_effect_from_table(
    effect: &str,
    params: &toml::Table,
    context: &str,
) -> Result<DspEffectParams, RpcError> {
    let mut table = params.clone();
    table.insert("type".to_owned(), toml::Value::String(effect.to_owned()));
    let parsed: DspEffectParams = toml::Value::Table(table).try_into().map_err(|err| {
        RpcError::new(
            RpcErrorCode::INVALID_PARAMS,
            format!("invalid DSP {context} ({effect}): {err}"),
        )
    })?;
    validate_dsp_effect(&parsed)?;
    Ok(parsed)
}

pub(super) fn dsp_slot_to_config(slot: &DspSlot) -> Result<DspSlotConfig, RpcError> {
    let (effect, params) = dsp_effect_to_table(&slot.effect)?;
    Ok(DspSlotConfig {
        slot_id: slot.slot_id.clone(),
        effect,
        bypassed: slot.bypassed,
        params,
    })
}

pub(super) fn dsp_slot_from_config(cfg: &DspSlotConfig) -> Result<DspSlot, RpcError> {
    let effect =
        dsp_effect_from_table(&cfg.effect, &cfg.params, &format!("slot {:?}", cfg.slot_id))?;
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
        dsp_chain: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_base64_state_blobs_strictly() {
        assert!(is_valid_base64(""));
        assert!(is_valid_base64("SGVsbG8="));
        assert!(is_valid_base64("SGVsbG8gd29ybGQ=\n"));
        assert!(!is_valid_base64("abc"));
        assert!(!is_valid_base64("SGVs=G8="));
        assert!(!is_valid_base64("SGVs==="));
        assert!(!is_valid_base64("SGVsbG8!"));
    }
}
