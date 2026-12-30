//! PipeWire registry property and metadata JSON parsers.

use pipewire as pw;
use pw::spa::utils::dict::DictRef;

use crate::model::{LinkId, MediaClass, NodeId, PortDirection, PortId, PwLink, PwNode, PwPort};
use crate::{MANAGED_PROPERTY, TARGET_OBJECT_METADATA_KEY};

pub(super) fn parse_nonzero_u32(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|&v| v > 0)
}

pub(super) fn parse_nonzero_u16(raw: &str) -> Option<u16> {
    raw.trim().parse::<u16>().ok().filter(|&v| v > 0)
}

/// Extracts the `"name"` string value from PipeWire's default node metadata JSON
/// (e.g. `{"name":"alsa_output.usb-headphones"}`).
pub(super) fn parse_default_node_name(json: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    let name = val.get("name")?.as_str()?;
    (!name.is_empty()).then(|| name.to_owned())
}

fn is_klang_managed_node(name: &str, managed_prop: Option<&str>) -> bool {
    managed_prop.map_or_else(
        || {
            name.starts_with("klang.sink.")
                || name.starts_with("klang.source.")
                || name.starts_with("klang.send.")
        },
        |v| v == "true",
    )
}

pub(super) fn parse_node(id: u32, props: &DictRef) -> Option<PwNode> {
    let name = props
        .get("node.name")
        .map_or_else(|| format!("node-{id}"), ToOwned::to_owned);
    // PipeWire's registry `global` event only forwards a standard subset of node properties
    // and omits custom keys like `klang.managed`, so fall back to Klang's deterministic
    // `klang.sink.*` / `klang.source.*` / `klang.send.*` naming prefixes as well.
    let klang_managed = is_klang_managed_node(&name, props.get(MANAGED_PROPERTY));
    let media_class = match props.get("media.class") {
        Some("Audio/Sink") if klang_managed => MediaClass::VirtualSink,
        Some("Audio/Sink") => MediaClass::AudioSink,
        Some("Audio/Source/Virtual") if klang_managed => MediaClass::VirtualSource,
        Some("Audio/Source" | "Audio/Source/Virtual") => MediaClass::AudioSource,
        Some("Stream/Output/Audio") => MediaClass::StreamOutputAudio,
        Some("Stream/Input/Audio") => MediaClass::StreamInputAudio,
        // Standalone Klang send-trim `pw_filter` nodes intentionally omit `media.class` so
        // desktop audio settings never list them as output devices.
        None if name.starts_with("klang.send.") => MediaClass::VirtualSink,
        _ => return None,
    };

    let description = props
        .get("node.description")
        .or_else(|| props.get("node.nick"))
        .or_else(|| props.get("application.name"))
        .map_or_else(|| name.clone(), ToOwned::to_owned);

    Some(PwNode {
        id: NodeId(id),
        name,
        description,
        media_class,
        klang_managed,
        passive: props.get("node.passive") == Some("true"),
        application_name: props.get("application.name").map(ToOwned::to_owned),
        media_name: props
            .get("media.name")
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned),
        binary: props
            .get("application.process.binary")
            .map(ToOwned::to_owned),
        media_role: props.get("media.role").map(ToOwned::to_owned),
        pid: props
            .get("application.process.id")
            .and_then(parse_nonzero_u32),
        icon_name: props
            .get("application.icon-name")
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned),
        target_object: props.get(TARGET_OBJECT_METADATA_KEY).map(ToOwned::to_owned),
        device_serial: props.get("device.serial").map(ToOwned::to_owned),
        bluetooth_address: props.get("api.bluez5.address").map(ToOwned::to_owned),
        audio_channels: props.get("audio.channels").and_then(parse_nonzero_u16),
        gain_db: 0.0,
        muted: false,
    })
}

pub(super) fn parse_port(id: u32, props: &DictRef) -> Option<PwPort> {
    let node_id: u32 = props.get("node.id")?.parse().ok()?;
    let direction = match props.get("port.direction")? {
        "in" => PortDirection::Input,
        "out" => PortDirection::Output,
        _ => return None,
    };
    let name = props
        .get("port.name")
        .map_or_else(|| format!("port-{id}"), ToOwned::to_owned);
    let channel = props.get("audio.channel").map(ToOwned::to_owned);
    Some(PwPort {
        id: PortId(id),
        node_id: NodeId(node_id),
        name,
        direction,
        channel,
    })
}

pub(super) fn parse_link(id: u32, props: &DictRef) -> Option<PwLink> {
    let output_node: u32 = props.get("link.output.node")?.parse().ok()?;
    let output_port: u32 = props.get("link.output.port")?.parse().ok()?;
    let input_node: u32 = props.get("link.input.node")?.parse().ok()?;
    let input_port: u32 = props.get("link.input.port")?.parse().ok()?;
    Some(PwLink {
        id: LinkId(id),
        output_node: NodeId(output_node),
        output_port: PortId(output_port),
        input_node: NodeId(input_node),
        input_port: PortId(input_port),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_node_name_handles_plain_and_escaped_json() {
        assert_eq!(
            parse_default_node_name(r#"{"name":"alsa_output.usb-headphones"}"#).as_deref(),
            Some("alsa_output.usb-headphones")
        );
        assert_eq!(
            parse_default_node_name(r#"{ "name" : "klang.sink.\"comms\"" }"#).as_deref(),
            Some(r#"klang.sink."comms""#)
        );
        assert_eq!(
            parse_default_node_name(r#"{"name":"line1\n\u0041"}"#).as_deref(),
            Some("line1\nA")
        );
        assert_eq!(parse_default_node_name(r#"{"name":""}"#), None);
        assert_eq!(parse_default_node_name("{}"), None);
    }

    #[test]
    fn parse_nonzero_u32_rejects_zero_and_invalid() {
        assert_eq!(parse_nonzero_u32("48000"), Some(48_000));
        assert_eq!(parse_nonzero_u32(" 128 "), Some(128));
        assert_eq!(parse_nonzero_u32("0"), None);
        assert_eq!(parse_nonzero_u32("abc"), None);
    }

    #[test]
    fn klang_managed_node_detected_by_property_or_prefix() {
        assert!(is_klang_managed_node("custom", Some("true")));
        assert!(is_klang_managed_node("klang.sink.comms", None));
        assert!(is_klang_managed_node("klang.source.mic", None));
        assert!(!is_klang_managed_node("klang.sink.comms", Some("false")));
        assert!(!is_klang_managed_node("alsa_output.pci-0000", None));
        assert!(!is_klang_managed_node("klang.other.foo", Some("false")));
    }
}
