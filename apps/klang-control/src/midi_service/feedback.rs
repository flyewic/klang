//! Surface feedback: turns Klang's live mixer state into MIDI output so button LEDs, encoder
//! rings, and motor faders follow the software, layer by layer.

use std::collections::HashMap;

use klang_protocol::{MidiAction, MidiBinding, MidiMatcher, MidiSurface};

use super::router::{MidiMessage, invert_gain_taper};

/// Snapshot of the mixer values feedback can reflect, keyed by binding target.
#[derive(Debug, Clone, Default)]
pub(crate) struct MixerSnapshot {
    pub gains: HashMap<String, f32>,
    pub pans: HashMap<String, f32>,
    pub mutes: HashMap<String, bool>,
    pub solos: HashMap<String, bool>,
    pub monos: HashMap<String, bool>,
}

/// One feedback message to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FeedbackOut<'a> {
    /// Port to send to (`None` = every enabled port).
    pub device: Option<&'a str>,
    /// Message to send.
    pub message: MidiMessage,
    /// The control's own input matcher (lets callers avoid echoing to a fader being moved).
    pub input: Option<MidiMatcher>,
    /// Whether the control reports absolute positions (fader/pot).
    pub absolute_continuous: bool,
}

/// Computes the desired feedback value for every surface control that has feedback enabled.
pub(crate) fn feedback_messages<'a>(
    surfaces: &'a [MidiSurface],
    bindings: &[MidiBinding],
    layer: u8,
    mixer: &MixerSnapshot,
) -> Vec<FeedbackOut<'a>> {
    let mut out = Vec::new();
    for surface in surfaces {
        for control in &surface.controls {
            let Some(fb) = control.feedback else {
                continue;
            };
            let Some(matcher) = fb.matcher.or(control.matcher) else {
                continue;
            };
            let on = |state: bool| if state { fb.on_value } else { fb.off_value };
            let value = if surface.shift.as_deref() == Some(control.id.as_str()) {
                on(layer > 0)
            } else {
                let binding = bindings.iter().find(|b| {
                    b.enabled
                        && b.layer == layer
                        && b.control
                            .as_ref()
                            .is_some_and(|r| r.surface == surface.id && r.control == control.id)
                });
                match binding.map(|b| &b.action) {
                    Some(MidiAction::Mute { target, .. }) => {
                        on(mixer.mutes.get(target).copied().unwrap_or(false))
                    }
                    Some(MidiAction::Solo { target, .. }) => {
                        on(mixer.solos.get(target).copied().unwrap_or(false))
                    }
                    Some(MidiAction::Mono { target, .. }) => {
                        on(mixer.monos.get(target).copied().unwrap_or(false))
                    }
                    Some(MidiAction::Gain {
                        target,
                        min_db,
                        max_db,
                        taper,
                        ..
                    }) => {
                        let Some(&db) = mixer.gains.get(target) else {
                            continue;
                        };
                        let norm =
                            invert_gain_taper(*taper, min_db.min(*max_db), min_db.max(*max_db), db);
                        scale(norm)
                    }
                    Some(MidiAction::Pan { target, .. }) => {
                        let Some(&pan) = mixer.pans.get(target) else {
                            continue;
                        };
                        scale(f32::midpoint(pan, 1.0))
                    }
                    // DSP parameter values are not mirrored, so leave the control where it is.
                    Some(MidiAction::DspParam { .. }) => continue,
                    // Unassigned. Bypass state is not mirrored; profile/undo/redo are momentary.
                    None
                    | Some(
                        MidiAction::DspBypass { .. }
                        | MidiAction::LoadProfile { .. }
                        | MidiAction::Undo
                        | MidiAction::Redo,
                    ) => fb.off_value,
                }
            };
            let Some(message) = message_for(matcher, value) else {
                continue;
            };
            out.push(FeedbackOut {
                device: surface.device.as_deref(),
                message,
                input: control.matcher,
                absolute_continuous: control.kind.is_continuous()
                    && control.input == klang_protocol::MidiInputMode::Absolute,
            });
        }
    }
    out
}

fn scale(norm: f32) -> u8 {
    // Truncation is intended: `norm` is clamped to 0..=1, so the product fits in 0..=127.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::as_conversions,
        reason = "clamped to 0..=127 before the cast"
    )]
    let v = (norm.clamp(0.0, 1.0) * 127.0).round() as u8;
    v
}

const fn message_for(matcher: MidiMatcher, value: u8) -> Option<MidiMessage> {
    let value = if value > 127 { 127 } else { value };
    match matcher {
        MidiMatcher::Cc {
            channel,
            controller,
        } => Some(MidiMessage::ControlChange {
            channel,
            controller,
            value,
        }),
        MidiMatcher::Note { channel, note } => Some(MidiMessage::NoteOn {
            channel,
            note,
            velocity: value,
        }),
        MidiMatcher::ProgramChange { .. } | MidiMatcher::PitchBend { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use klang_protocol::{
        MidiButtonMode, MidiControl, MidiControlKind, MidiControlRef, MidiFeedback, MidiInputMode,
        MidiTakeover, MidiTaper,
    };

    use super::*;

    fn button(id: &str, cc: u8, feedback: Option<MidiFeedback>) -> MidiControl {
        MidiControl {
            id: id.to_owned(),
            label: None,
            kind: MidiControlKind::Button,
            col: 0,
            row: 0,
            row_span: 1,
            col_span: 1,
            matcher: Some(MidiMatcher::Cc {
                channel: 0,
                controller: cc,
            }),
            confirmed: true,
            input: MidiInputMode::Absolute,
            feedback,
        }
    }

    fn bind(control: &str, layer: u8, action: MidiAction) -> MidiBinding {
        MidiBinding {
            id: format!("{control}-{layer}"),
            label: None,
            enabled: true,
            device: None,
            matcher: MidiMatcher::Cc {
                channel: 0,
                controller: 0,
            },
            action,
            control: Some(MidiControlRef {
                surface: "s".to_owned(),
                control: control.to_owned(),
            }),
            layer,
            input: MidiInputMode::Absolute,
        }
    }

    fn value_of(out: &[FeedbackOut<'_>], cc: u8) -> Option<u8> {
        out.iter().find_map(|o| match o.message {
            MidiMessage::ControlChange {
                controller, value, ..
            } if controller == cc => Some(value),
            MidiMessage::ControlChange { .. }
            | MidiMessage::NoteOn { .. }
            | MidiMessage::NoteOff { .. }
            | MidiMessage::ProgramChange { .. }
            | MidiMessage::PitchBend { .. } => None,
        })
    }

    #[test]
    fn leds_follow_mute_state_per_layer_and_shift_lights_up() {
        let mut knob = button("knob", 16, Some(MidiFeedback::default()));
        knob.kind = MidiControlKind::Encoder;
        let surfaces = vec![MidiSurface {
            id: "s".to_owned(),
            name: "S".to_owned(),
            port_match: None,
            device: Some("Dev".to_owned()),
            shift: Some("shift".to_owned()),
            controls: vec![
                button("mute", 48, Some(MidiFeedback::default())),
                button("shift", 70, Some(MidiFeedback::default())),
                button("plain", 49, None),
                knob,
            ],
        }];
        let bindings = vec![
            bind(
                "mute",
                0,
                MidiAction::Mute {
                    target: "mic".to_owned(),
                    mode: MidiButtonMode::Toggle,
                },
            ),
            bind(
                "mute",
                1,
                MidiAction::Mute {
                    target: "music".to_owned(),
                    mode: MidiButtonMode::Toggle,
                },
            ),
            bind(
                "knob",
                0,
                MidiAction::Gain {
                    target: "mic".to_owned(),
                    min_db: -60.0,
                    max_db: 0.0,
                    taper: MidiTaper::Linear,
                    takeover: MidiTakeover::Pickup,
                },
            ),
        ];
        let mut mixer = MixerSnapshot::default();
        mixer.mutes.insert("mic".to_owned(), true);
        mixer.mutes.insert("music".to_owned(), false);
        mixer.gains.insert("mic".to_owned(), -30.0);

        let base = feedback_messages(&surfaces, &bindings, 0, &mixer);
        assert_eq!(value_of(&base, 48), Some(127));
        assert_eq!(value_of(&base, 70), Some(0));
        assert_eq!(value_of(&base, 49), None, "no feedback configured");
        assert_eq!(value_of(&base, 16), Some(64));
        assert_eq!(base[0].device, Some("Dev"));

        let shifted = feedback_messages(&surfaces, &bindings, 1, &mixer);
        assert_eq!(value_of(&shifted, 48), Some(0));
        assert_eq!(value_of(&shifted, 70), Some(127));
        // Nothing assigned to the knob on layer 1: its ring goes dark.
        assert_eq!(value_of(&shifted, 16), Some(0));
    }
}
