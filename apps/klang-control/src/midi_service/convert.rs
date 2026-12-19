//! Conversions between `klang-protocol` MIDI wire types and `klang-config` persisted types.

use klang_config::{
    MidiControlConfig, MidiControlKindConfig, MidiControlRefConfig, MidiFeedbackConfig,
    MidiInputModeConfig, MidiMatcherConfig, MidiRelativeEncodingConfig, MidiSurfaceConfig,
};
use klang_protocol::{
    MidiControl, MidiControlKind, MidiControlRef, MidiFeedback, MidiInputMode, MidiMatcher,
    MidiRelativeEncoding, MidiSurface,
};

pub(crate) const fn matcher_from_config(m: MidiMatcherConfig) -> MidiMatcher {
    match m {
        MidiMatcherConfig::Cc {
            channel,
            controller,
        } => MidiMatcher::Cc {
            channel,
            controller,
        },
        MidiMatcherConfig::Note { channel, note } => MidiMatcher::Note { channel, note },
        MidiMatcherConfig::ProgramChange { channel } => MidiMatcher::ProgramChange { channel },
        MidiMatcherConfig::PitchBend { channel } => MidiMatcher::PitchBend { channel },
    }
}

pub(crate) const fn matcher_to_config(m: MidiMatcher) -> MidiMatcherConfig {
    match m {
        MidiMatcher::Cc {
            channel,
            controller,
        } => MidiMatcherConfig::Cc {
            channel,
            controller,
        },
        MidiMatcher::Note { channel, note } => MidiMatcherConfig::Note { channel, note },
        MidiMatcher::ProgramChange { channel } => MidiMatcherConfig::ProgramChange { channel },
        MidiMatcher::PitchBend { channel } => MidiMatcherConfig::PitchBend { channel },
    }
}

pub(crate) const fn input_from_config(m: MidiInputModeConfig) -> MidiInputMode {
    match m {
        MidiInputModeConfig::Absolute => MidiInputMode::Absolute,
        MidiInputModeConfig::Latching => MidiInputMode::Latching,
        MidiInputModeConfig::Relative { encoding } => MidiInputMode::Relative {
            encoding: match encoding {
                MidiRelativeEncodingConfig::TwosComplement => MidiRelativeEncoding::TwosComplement,
                MidiRelativeEncodingConfig::BinaryOffset => MidiRelativeEncoding::BinaryOffset,
                MidiRelativeEncodingConfig::SignedBit => MidiRelativeEncoding::SignedBit,
            },
        },
    }
}

pub(crate) const fn input_to_config(m: MidiInputMode) -> MidiInputModeConfig {
    match m {
        MidiInputMode::Absolute => MidiInputModeConfig::Absolute,
        MidiInputMode::Latching => MidiInputModeConfig::Latching,
        MidiInputMode::Relative { encoding } => MidiInputModeConfig::Relative {
            encoding: match encoding {
                MidiRelativeEncoding::TwosComplement => MidiRelativeEncodingConfig::TwosComplement,
                MidiRelativeEncoding::BinaryOffset => MidiRelativeEncodingConfig::BinaryOffset,
                MidiRelativeEncoding::SignedBit => MidiRelativeEncodingConfig::SignedBit,
            },
        },
    }
}

pub(crate) fn control_ref_from_config(r: &MidiControlRefConfig) -> MidiControlRef {
    MidiControlRef {
        surface: r.surface.clone(),
        control: r.control.clone(),
    }
}

pub(crate) fn control_ref_to_config(r: &MidiControlRef) -> MidiControlRefConfig {
    MidiControlRefConfig {
        surface: r.surface.clone(),
        control: r.control.clone(),
    }
}

const fn kind_from_config(k: MidiControlKindConfig) -> MidiControlKind {
    match k {
        MidiControlKindConfig::Fader => MidiControlKind::Fader,
        MidiControlKindConfig::Knob => MidiControlKind::Knob,
        MidiControlKindConfig::Encoder => MidiControlKind::Encoder,
        MidiControlKindConfig::Button => MidiControlKind::Button,
        MidiControlKindConfig::Pad => MidiControlKind::Pad,
    }
}

const fn kind_to_config(k: MidiControlKind) -> MidiControlKindConfig {
    match k {
        MidiControlKind::Fader => MidiControlKindConfig::Fader,
        MidiControlKind::Knob => MidiControlKindConfig::Knob,
        MidiControlKind::Encoder => MidiControlKindConfig::Encoder,
        MidiControlKind::Button => MidiControlKindConfig::Button,
        MidiControlKind::Pad => MidiControlKindConfig::Pad,
    }
}

fn control_from_config(c: &MidiControlConfig) -> MidiControl {
    MidiControl {
        id: c.id.clone(),
        label: c.label.clone(),
        kind: kind_from_config(c.kind),
        col: c.col,
        row: c.row,
        row_span: c.row_span.max(1),
        col_span: c.col_span.max(1),
        matcher: c.matcher.map(matcher_from_config),
        confirmed: c.confirmed,
        input: input_from_config(c.input),
        feedback: c.feedback.map(|f| MidiFeedback {
            matcher: f.matcher.map(matcher_from_config),
            on_value: f.on_value,
            off_value: f.off_value,
        }),
    }
}

fn control_to_config(c: &MidiControl) -> MidiControlConfig {
    MidiControlConfig {
        id: c.id.clone(),
        label: c.label.clone(),
        kind: kind_to_config(c.kind),
        col: c.col,
        row: c.row,
        row_span: c.row_span.max(1),
        col_span: c.col_span.max(1),
        matcher: c.matcher.map(matcher_to_config),
        confirmed: c.confirmed,
        input: input_to_config(c.input),
        feedback: c.feedback.map(|f| MidiFeedbackConfig {
            matcher: f.matcher.map(matcher_to_config),
            on_value: f.on_value,
            off_value: f.off_value,
        }),
    }
}

pub(crate) fn surface_from_config(s: &MidiSurfaceConfig) -> MidiSurface {
    MidiSurface {
        id: s.id.clone(),
        name: s.name.clone(),
        port_match: s.port_match.clone(),
        device: s.device.clone(),
        shift: s.shift.clone(),
        controls: s.controls.iter().map(control_from_config).collect(),
    }
}

pub(crate) fn surface_to_config(s: &MidiSurface) -> MidiSurfaceConfig {
    surface_to_config_with_description(s, None)
}

pub(crate) fn surface_to_config_with_description(
    s: &MidiSurface,
    description: Option<&str>,
) -> MidiSurfaceConfig {
    MidiSurfaceConfig {
        id: s.id.clone(),
        name: s.name.clone(),
        description: description.map(str::to_owned),
        port_match: s.port_match.clone(),
        device: s.device.clone(),
        shift: s.shift.clone(),
        controls: s.controls.iter().map(control_to_config).collect(),
    }
}

/// Validates a surface with the same rules `midi.toml` loading applies.
pub(crate) fn validate_surface(s: &MidiSurface) -> Result<(), String> {
    surface_to_config_with_description(s, None)
        .validate()
        .map_err(|e| e.to_string())
}

/// Serializes a surface as a standalone, shareable TOML file. The concrete `device` is dropped
/// so the file works on any machine.
pub(crate) fn surface_to_toml(s: &MidiSurface) -> Result<String, String> {
    surface_to_toml_with_description(s, None)
}

pub(crate) fn surface_to_toml_with_description(
    s: &MidiSurface,
    description: Option<&str>,
) -> Result<String, String> {
    let mut cfg = surface_to_config_with_description(s, description);
    cfg.device = None;
    toml::to_string_pretty(&cfg).map_err(|e| format!("encoding surface TOML: {e}"))
}

/// Parses and validates a standalone surface TOML file.
#[cfg(test)]
pub(crate) fn surface_from_toml(raw: &str) -> Result<MidiSurface, String> {
    surface_from_toml_with_description(raw).map(|(surface, _)| surface)
}

/// Parses and validates a standalone surface TOML file, also returning its optional description
/// (the protocol surface itself has no description field).
pub(crate) fn surface_from_toml_with_description(
    raw: &str,
) -> Result<(MidiSurface, Option<String>), String> {
    let cfg: MidiSurfaceConfig =
        toml::from_str(raw).map_err(|e| format!("invalid surface file: {e}"))?;
    cfg.validate().map_err(|e| e.to_string())?;
    let description = cfg.description.clone();
    Ok((surface_from_config(&cfg), description))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_toml_roundtrip_drops_device_and_keeps_description() {
        let surface = MidiSurface {
            id: "nano".to_owned(),
            name: "nano".to_owned(),
            port_match: Some("nano*".to_owned()),
            device: Some("nanoKONTROL2 MIDI 1".to_owned()),
            shift: None,
            controls: vec![MidiControl {
                id: "k1".to_owned(),
                label: None,
                kind: MidiControlKind::Encoder,
                col: 0,
                row: 0,
                row_span: 1,
                col_span: 1,
                matcher: Some(MidiMatcher::Cc {
                    channel: 0,
                    controller: 16,
                }),
                confirmed: true,
                input: MidiInputMode::Relative {
                    encoding: MidiRelativeEncoding::SignedBit,
                },
                feedback: Some(MidiFeedback::default()),
            }],
        };
        let raw =
            surface_to_toml_with_description(&surface, Some("Studio desk controller")).unwrap();
        assert!(raw.contains("description = \"Studio desk controller\""));
        assert!(raw.contains("[[control]]"));
        let (back, description) = surface_from_toml_with_description(&raw).unwrap();
        assert_eq!(description.as_deref(), Some("Studio desk controller"));
        assert_eq!(back.device, None);
        assert_eq!(back.controls, surface.controls);
        assert!(surface_from_toml("id = 3").is_err());
    }
}
