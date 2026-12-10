//! Surface capture: watches the incoming MIDI stream while the user moves one physical control,
//! then decides what the control is (fader or knob, momentary or latching button, relative
//! encoder and its encoding, pad) from the shape of the burst it sent.
//!
//! Pure logic with explicit timestamps so it is fully unit-testable.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use klang_protocol::{
    MidiControlKind, MidiDetectedControl, MidiInputMode, MidiMatcher, MidiRelativeEncoding,
};

use super::router::MidiMessage;

/// How long a candidate control is observed before it is classified.
const OBSERVE_WINDOW: Duration = Duration::from_millis(350);
/// Buttons that send "on" without "off" within this time are treated as hardware-latching.
const BUTTON_WINDOW: Duration = Duration::from_millis(600);
/// Minimum 7-bit change from a control's first value before it counts as moved.
const MOVE_THRESHOLD: u8 = 3;
/// Identical consecutive CC values needed to recognise a relative encoder.
const RELATIVE_REPEATS: usize = 3;
/// Messages older than this are dropped from the per-control history.
const HISTORY_SPAN: Duration = Duration::from_millis(400);

/// A captured control and the port it was moved on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Captured {
    pub port_name: String,
    pub detected: MidiDetectedControl,
}

#[derive(Debug, Clone)]
struct Candidate {
    port_name: String,
    matcher: MidiMatcher,
    since: Instant,
    samples: Vec<MidiMessage>,
}

/// One capture session: either a single control (walk-the-board) or discover mode.
#[derive(Debug, Clone)]
pub(crate) struct CaptureSession {
    pub surface_id: String,
    pub control_id: Option<String>,
    ignore: HashSet<MidiMatcher>,
    first_value: HashMap<(String, MidiMatcher), u8>,
    history: HashMap<(String, MidiMatcher), Vec<(Instant, u8)>>,
    candidate: Option<Candidate>,
}

impl CaptureSession {
    /// Starts a session. `ignore` holds matchers that already belong to other confirmed
    /// controls, so the tail of the previous control's movement is never captured twice.
    pub(crate) fn new(
        surface_id: String,
        control_id: Option<String>,
        ignore: HashSet<MidiMatcher>,
    ) -> Self {
        Self {
            surface_id,
            control_id,
            ignore,
            first_value: HashMap::new(),
            history: HashMap::new(),
            candidate: None,
        }
    }

    /// Adds a matcher to the ignore set (discover mode, after each capture).
    pub(crate) fn ignore(&mut self, matcher: MidiMatcher) {
        self.ignore.insert(matcher);
        self.first_value.retain(|(_, m), _| *m != matcher);
        self.history.retain(|(_, m), _| *m != matcher);
    }

    /// Whether a candidate is being observed (the caller should keep calling [`Self::poll`]).
    pub(crate) const fn observing(&self) -> bool {
        self.candidate.is_some()
    }

    /// Feeds one incoming message. Returns a capture when the candidate's burst is complete.
    pub(crate) fn feed(
        &mut self,
        now: Instant,
        port_name: &str,
        message: MidiMessage,
    ) -> Option<Captured> {
        let matcher = message.matcher();
        if self.ignore.contains(&matcher) || matches!(message, MidiMessage::ProgramChange { .. }) {
            return None;
        }

        if let Some(c) = &mut self.candidate {
            if c.matcher == matcher && c.port_name == port_name {
                c.samples.push(message);
                // A button released inside the window is complete: no need to wait.
                let cc_release = matches!(message, MidiMessage::ControlChange { value: 0, .. })
                    && looks_like_button(&c.samples);
                if is_release(message) || cc_release {
                    return self.finish();
                }
            }
            return self.poll(now);
        }

        if self.is_deliberate(now, port_name, message) {
            let mut samples: Vec<MidiMessage> = self
                .history
                .get(&(port_name.to_owned(), matcher))
                .map_or_else(Vec::new, |h| {
                    h.iter().map(|&(_, v)| with_value(message, v)).collect()
                });
            if samples.last() != Some(&message) {
                samples.push(message);
            }
            self.candidate = Some(Candidate {
                port_name: port_name.to_owned(),
                matcher,
                since: now,
                samples,
            });
        }
        None
    }

    /// Closes the observation window once it has elapsed.
    pub(crate) fn poll(&mut self, now: Instant) -> Option<Captured> {
        let c = self.candidate.as_ref()?;
        let window = if looks_like_button(&c.samples) {
            BUTTON_WINDOW
        } else {
            OBSERVE_WINDOW
        };
        if now.duration_since(c.since) >= window {
            self.finish()
        } else {
            None
        }
    }

    fn finish(&mut self) -> Option<Captured> {
        let c = self.candidate.take()?;
        self.first_value.clear();
        self.history.clear();
        Some(Captured {
            port_name: c.port_name,
            detected: classify(c.matcher, &c.samples),
        })
    }

    /// Whether `message` is an intentional movement rather than idle jitter.
    fn is_deliberate(&mut self, now: Instant, port_name: &str, message: MidiMessage) -> bool {
        let key = (port_name.to_owned(), message.matcher());
        match message {
            MidiMessage::NoteOn { velocity, .. } => velocity > 0,
            MidiMessage::NoteOff { .. } | MidiMessage::ProgramChange { .. } => false,
            MidiMessage::PitchBend { .. } => true,
            MidiMessage::ControlChange { value, .. } => {
                let history = self.history.entry(key.clone()).or_default();
                history.retain(|(t, _)| now.duration_since(*t) <= HISTORY_SPAN);
                history.push((now, value));
                // Absolute controls only send on change, so a run of identical values can
                // only be an encoder ticking.
                let repeats = history
                    .iter()
                    .rev()
                    .take_while(|(_, v)| *v == value)
                    .count();
                if repeats >= RELATIVE_REPEATS {
                    return true;
                }
                if let Some(&first) = self.first_value.get(&key) {
                    value.abs_diff(first) >= MOVE_THRESHOLD
                } else {
                    self.first_value.insert(key, value);
                    // A full-scale "on" with no history is a button press.
                    value == 127
                }
            }
        }
    }
}

const fn is_release(message: MidiMessage) -> bool {
    matches!(
        message,
        MidiMessage::NoteOff { .. } | MidiMessage::NoteOn { velocity: 0, .. }
    )
}

const fn with_value(template: MidiMessage, value: u8) -> MidiMessage {
    match template {
        MidiMessage::ControlChange {
            channel,
            controller,
            ..
        } => MidiMessage::ControlChange {
            channel,
            controller,
            value,
        },
        other @ (MidiMessage::NoteOn { .. }
        | MidiMessage::NoteOff { .. }
        | MidiMessage::ProgramChange { .. }
        | MidiMessage::PitchBend { .. }) => other,
    }
}

fn cc_values(samples: &[MidiMessage]) -> Vec<u8> {
    samples
        .iter()
        .filter_map(|m| match *m {
            MidiMessage::ControlChange { value, .. } => Some(value),
            MidiMessage::NoteOn { .. }
            | MidiMessage::NoteOff { .. }
            | MidiMessage::ProgramChange { .. }
            | MidiMessage::PitchBend { .. } => None,
        })
        .collect()
}

/// CC bursts made only of `0` and one high "on" value.
fn looks_like_button(samples: &[MidiMessage]) -> bool {
    let values = cc_values(samples);
    if values.is_empty() {
        return samples
            .iter()
            .any(|m| matches!(m, MidiMessage::NoteOn { .. }));
    }
    let on: HashSet<u8> = values.iter().copied().filter(|&v| v != 0).collect();
    on.len() <= 1 && on.iter().all(|&v| v >= 64) && !has_repeats(&values)
}

fn has_repeats(values: &[u8]) -> bool {
    values
        .iter()
        .zip(values.iter().skip(1))
        .any(|(a, b)| a == b)
}

/// Decides kind and input mode from a captured burst.
pub(crate) fn classify(matcher: MidiMatcher, samples: &[MidiMessage]) -> MidiDetectedControl {
    let detected = |kind, input| MidiDetectedControl {
        matcher,
        kind,
        input,
    };
    match matcher {
        MidiMatcher::Note { .. } => detected(MidiControlKind::Pad, MidiInputMode::Absolute),
        MidiMatcher::PitchBend { .. } => detected(MidiControlKind::Fader, MidiInputMode::Absolute),
        MidiMatcher::ProgramChange { .. } => {
            detected(MidiControlKind::Button, MidiInputMode::Absolute)
        }
        MidiMatcher::Cc { .. } => {
            let values = cc_values(samples);
            if has_repeats(&values) {
                return detected(
                    MidiControlKind::Encoder,
                    MidiInputMode::Relative {
                        encoding: relative_encoding(&values),
                    },
                );
            }
            if looks_like_button(samples) {
                let distinct: HashSet<u8> = values.iter().copied().collect();
                let input = if distinct.len() >= 2 {
                    MidiInputMode::Absolute
                } else {
                    MidiInputMode::Latching
                };
                return detected(MidiControlKind::Button, input);
            }
            detected(MidiControlKind::Knob, MidiInputMode::Absolute)
        }
    }
}

fn relative_encoding(values: &[u8]) -> MidiRelativeEncoding {
    let has = |lo: u8, hi: u8| values.iter().any(|v| (lo..=hi).contains(v));
    let small = has(1, 15);
    let near_top = has(113, 127);
    let above_mid = has(65, 79);
    let below_mid = has(49, 63);
    if below_mid {
        MidiRelativeEncoding::BinaryOffset
    } else if near_top {
        MidiRelativeEncoding::TwosComplement
    } else if small && above_mid {
        MidiRelativeEncoding::SignedBit
    } else if above_mid {
        MidiRelativeEncoding::BinaryOffset
    } else {
        MidiRelativeEncoding::TwosComplement
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: &str = "Test MIDI 1";

    fn cc(controller: u8, value: u8) -> MidiMessage {
        MidiMessage::ControlChange {
            channel: 0,
            controller,
            value,
        }
    }

    fn session() -> CaptureSession {
        CaptureSession::new("s".to_owned(), Some("c".to_owned()), HashSet::new())
    }

    /// Feeds `(ms, message)` pairs and polls well after the last one.
    fn run(s: &mut CaptureSession, events: &[(u64, MidiMessage)]) -> Option<Captured> {
        let t0 = Instant::now();
        for &(ms, msg) in events {
            if let Some(c) = s.feed(t0 + Duration::from_millis(ms), PORT, msg) {
                return Some(c);
            }
        }
        let last = events.last().map_or(0, |e| e.0);
        s.poll(t0 + Duration::from_millis(last + 1000))
    }

    #[test]
    fn fader_sweep_is_an_absolute_continuous_control() {
        let mut s = session();
        let events: Vec<_> = (0..12u8)
            .map(|i| (u64::from(i) * 10, cc(3, 40 + i * 3)))
            .collect();
        let c = run(&mut s, &events).unwrap();
        assert_eq!(c.port_name, PORT);
        assert_eq!(c.detected.kind, MidiControlKind::Knob);
        assert_eq!(c.detected.input, MidiInputMode::Absolute);
        assert_eq!(
            c.detected.matcher,
            MidiMatcher::Cc {
                channel: 0,
                controller: 3
            }
        );
    }

    #[test]
    fn idle_jitter_is_never_captured() {
        let mut s = session();
        let events: Vec<_> = (0..20)
            .map(|i| (i * 30, cc(7, if i % 2 == 0 { 64 } else { 65 })))
            .collect();
        assert_eq!(run(&mut s, &events), None);
    }

    #[test]
    fn momentary_button_completes_on_release() {
        let mut s = session();
        let t0 = Instant::now();
        assert_eq!(s.feed(t0, PORT, cc(23, 127)), None);
        assert!(s.observing());
        let c = s
            .feed(t0 + Duration::from_millis(120), PORT, cc(23, 0))
            .unwrap_or_else(|| s.poll(t0 + Duration::from_secs(1)).unwrap());
        assert_eq!(c.detected.kind, MidiControlKind::Button);
        assert_eq!(c.detected.input, MidiInputMode::Absolute);
    }

    #[test]
    fn button_without_release_is_latching() {
        let mut s = session();
        let c = run(&mut s, &[(0, cc(48, 127))]).unwrap();
        assert_eq!(c.detected.kind, MidiControlKind::Button);
        assert_eq!(c.detected.input, MidiInputMode::Latching);
    }

    #[test]
    fn note_press_is_a_pad_and_completes_on_note_off() {
        let mut s = session();
        let t0 = Instant::now();
        let on = MidiMessage::NoteOn {
            channel: 9,
            note: 36,
            velocity: 90,
        };
        let off = MidiMessage::NoteOff {
            channel: 9,
            note: 36,
            velocity: 0,
        };
        assert_eq!(s.feed(t0, PORT, on), None);
        let c = s.feed(t0 + Duration::from_millis(80), PORT, off).unwrap();
        assert_eq!(c.detected.kind, MidiControlKind::Pad);
    }

    #[test]
    fn encoders_are_detected_with_their_encoding() {
        let cases = [
            (vec![1, 1, 1, 2, 1], MidiRelativeEncoding::TwosComplement),
            (
                vec![127, 127, 127, 126],
                MidiRelativeEncoding::TwosComplement,
            ),
            (vec![65, 65, 65, 63, 63], MidiRelativeEncoding::BinaryOffset),
            (vec![63, 63, 63], MidiRelativeEncoding::BinaryOffset),
            (vec![1, 1, 1, 65, 65, 65], MidiRelativeEncoding::SignedBit),
        ];
        for (values, expected) in cases {
            let mut s = session();
            let events: Vec<_> = values
                .iter()
                .enumerate()
                .zip(0u64..)
                .map(|((_, &v), i)| (i * 15, cc(16, v)))
                .collect();
            let c = run(&mut s, &events).unwrap_or_else(|| panic!("no capture for {values:?}"));
            assert_eq!(c.detected.kind, MidiControlKind::Encoder, "{values:?}");
            assert_eq!(
                c.detected.input,
                MidiInputMode::Relative { encoding: expected },
                "{values:?}"
            );
        }
    }

    #[test]
    fn ignored_matchers_and_other_controls_do_not_hijack_the_candidate() {
        let ignored = MidiMatcher::Cc {
            channel: 0,
            controller: 3,
        };
        let mut s = CaptureSession::new("s".to_owned(), None, HashSet::from([ignored]));
        let t0 = Instant::now();
        // Tail of the previous (already captured) fader.
        for i in 0..5_u8 {
            assert_eq!(s.feed(t0, PORT, cc(3, 100 + i * 5)), None);
        }
        assert!(!s.observing());
        // The new control, interleaved with stray messages from another one.
        assert_eq!(
            s.feed(t0 + Duration::from_millis(10), PORT, cc(4, 127)),
            None
        );
        assert_eq!(
            s.feed(t0 + Duration::from_millis(20), PORT, cc(9, 50)),
            None
        );
        let c = s
            .feed(t0 + Duration::from_millis(60), PORT, cc(4, 0))
            .unwrap();
        assert_eq!(
            c.detected.matcher,
            MidiMatcher::Cc {
                channel: 0,
                controller: 4
            }
        );
    }
}
