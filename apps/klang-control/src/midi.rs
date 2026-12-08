//! MIDI message decoding, soft-takeover pickup tracker, MIDI Learn, and optional ALSA
//! sequencer input bridge with hotplug auto-subscription.

use std::collections::HashMap;

use klang_protocol::ToggleAction;

use crate::config::{ControlActionSpec, MidiBinding, MidiTrigger};
use crate::dispatch::ControlAction;

/// Threshold (normalized `0.0..=1.0`) within which a physical fader is considered caught up
/// with the software value during soft-takeover pickup.
const PICKUP_TOLERANCE: f32 = 0.03;

/// Decoded MIDI input event relevant to control surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidiEvent {
    /// Control Change (`channel: 0..=15`, `cc: 0..=127`, `value: 0..=127`).
    ControlChange { channel: u8, cc: u8, value: u8 },
    /// Note On with non-zero velocity (`channel: 0..=15`, `note: 0..=127`, `velocity: 1..=127`).
    NoteOn { channel: u8, note: u8, velocity: u8 },
}

impl MidiEvent {
    /// Parses a standard 3-byte MIDI channel voice message.
    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (&status, &d1, &d2) = (bytes.first()?, bytes.get(1)?, bytes.get(2)?);
        let kind = status & 0xF0;
        let channel = status & 0x0F;
        match kind {
            0xB0 => Some(Self::ControlChange {
                channel,
                cc: d1 & 0x7F,
                value: d2 & 0x7F,
            }),
            0x90 if (d2 & 0x7F) > 0 => Some(Self::NoteOn {
                channel,
                note: d1 & 0x7F,
                velocity: d2 & 0x7F,
            }),
            _ => None,
        }
    }

    /// Formats a human-readable MIDI Learn summary line.
    pub(crate) fn describe(self) -> String {
        match self {
            Self::ControlChange { channel, cc, value } => {
                format!("MIDI CC ch={channel} cc={cc} val={value}")
            }
            Self::NoteOn {
                channel,
                note,
                velocity,
            } => format!("MIDI NoteOn ch={channel} note={note} vel={velocity}"),
        }
    }
}

/// Per-binding soft-takeover pickup state preventing sudden volume jumps when a physical
/// fader position disagrees with `klangd`'s current gain.
#[derive(Debug, Default)]
pub(crate) struct PickupTracker {
    entries: HashMap<usize, PickupState>,
}

#[derive(Debug, Clone, Copy)]
struct PickupState {
    last_physical: f32,
    caught_up: bool,
}

impl PickupTracker {
    /// Marks all tracked bindings as needing pickup again (e.g. after external gain changes).
    pub(crate) fn invalidate_all(&mut self) {
        for st in self.entries.values_mut() {
            st.caught_up = false;
        }
    }

    /// Evaluates a new normalized physical position (`0.0..=1.0`) against `software_norm`.
    pub(crate) fn update(
        &mut self,
        binding_idx: usize,
        physical_norm: f32,
        software_norm: f32,
    ) -> bool {
        let phys = physical_norm.clamp(0.0, 1.0);
        let soft = software_norm.clamp(0.0, 1.0);

        if let Some(st) = self.entries.get_mut(&binding_idx) {
            if st.caught_up {
                st.last_physical = phys;
                return true;
            }
            let crossed = (st.last_physical <= soft && phys >= soft)
                || (st.last_physical >= soft && phys <= soft);
            let close = (phys - soft).abs() <= PICKUP_TOLERANCE;
            st.last_physical = phys;
            if crossed || close {
                st.caught_up = true;
                true
            } else {
                false
            }
        } else {
            let close = (phys - soft).abs() <= PICKUP_TOLERANCE;
            self.entries.insert(
                binding_idx,
                PickupState {
                    last_physical: phys,
                    caught_up: close,
                },
            );
            close
        }
    }
}

/// Converts a [`ControlActionSpec`] into a [`ControlAction`] (used for MIDI and hotkeys).
pub(crate) fn resolve_action(
    spec: &ControlActionSpec,
    norm: f32,
    binding_idx: Option<usize>,
    pickup: &mut PickupTracker,
    known_gains: &HashMap<String, f32>,
) -> Option<ControlAction> {
    match spec {
        ControlActionSpec::Gain {
            target,
            min_db,
            max_db,
            pickup: use_pickup,
        } => {
            let lo = min_db.min(*max_db);
            let hi = min_db.max(*max_db);
            let span = hi - lo;
            if *use_pickup
                && let Some(idx) = binding_idx
                && span > 1e-4
                && let Some(&current_db) = known_gains.get(target)
            {
                let soft_norm = ((current_db - lo) / span).clamp(0.0, 1.0);
                if !pickup.update(idx, norm, soft_norm) {
                    return None;
                }
            }
            let gain_db = (lo + norm.clamp(0.0, 1.0) * span).clamp(-96.0, 18.0);
            Some(ControlAction::SetGain {
                target: target.clone(),
                gain_db,
            })
        }
        ControlActionSpec::Mute { target } => Some(ControlAction::SetMute {
            target: target.clone(),
            action: ToggleAction::Toggle,
        }),
        ControlActionSpec::Solo { target } => Some(ControlAction::SetSolo {
            target: target.clone(),
            action: ToggleAction::Toggle,
        }),
        ControlActionSpec::Mono { target } => Some(ControlAction::SetMono {
            target: target.clone(),
            action: ToggleAction::Toggle,
        }),
        ControlActionSpec::Profile { name } => {
            Some(ControlAction::LoadProfile { name: name.clone() })
        }
        ControlActionSpec::Undo => Some(ControlAction::Undo),
        ControlActionSpec::Redo => Some(ControlAction::Redo),
    }
}

/// Maps a [`MidiEvent`] through configured [`MidiBinding`]s into [`ControlAction`]s.
pub(crate) fn map_midi_event(
    event: MidiEvent,
    bindings: &[MidiBinding],
    pickup: &mut PickupTracker,
    known_gains: &HashMap<String, f32>,
) -> Vec<ControlAction> {
    let mut out = Vec::new();
    for (idx, binding) in bindings.iter().enumerate() {
        match (event, binding.trigger) {
            (MidiEvent::ControlChange { channel, cc, value }, MidiTrigger::Cc(bind_cc))
                if channel == binding.channel && cc == bind_cc =>
            {
                let norm = f32::from(value) / 127.0;
                if let Some(action) =
                    resolve_action(&binding.action, norm, Some(idx), pickup, known_gains)
                {
                    out.push(action);
                }
            }
            (MidiEvent::NoteOn { channel, note, .. }, MidiTrigger::Note(bind_note))
                if channel == binding.channel && note == bind_note =>
            {
                if let Some(action) =
                    resolve_action(&binding.action, 1.0, None, pickup, known_gains)
                {
                    out.push(action);
                }
            }
            _ => {}
        }
    }
    out
}

/// Opens an ALSA sequencer input port and spawns a blocking reader thread with hotplug
/// auto-subscription and recoverable-error retries.
#[cfg(feature = "alsa-midi")]
pub(crate) fn spawn_alsa_midi_listener(
    tx: tokio::sync::mpsc::UnboundedSender<MidiEvent>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    use anyhow::Context as _;

    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let handle = std::thread::Builder::new()
        .name("klang-control-midi".to_owned())
        .spawn(move || run_alsa_midi_thread(&tx, &ready_tx))
        .context("spawning ALSA MIDI thread")?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(msg)) => anyhow::bail!("{msg}"),
        Err(_) => anyhow::bail!("ALSA MIDI thread exited before initialization"),
    }
}

#[cfg(feature = "alsa-midi")]
fn run_alsa_midi_thread(
    tx: &tokio::sync::mpsc::UnboundedSender<MidiEvent>,
    ready_tx: &std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    use alsa::seq::{Addr, EventType, PortCap, PortSubscribe, PortType, Seq};
    use std::ffi::CString;

    let seq = match Seq::open(None, Some(alsa::Direction::Capture), false) {
        Ok(s) => s,
        Err(err) => {
            drop(ready_tx.send(Err(format!("ALSA sequencer unavailable: {err}"))));
            return;
        }
    };
    if let Ok(name) = CString::new("klang-control")
        && let Err(err) = seq.set_client_name(&name)
    {
        tracing::debug!(error = %err, "failed to set ALSA MIDI client name");
    }
    let port = match seq.create_simple_port(
        &CString::new("midi-in").unwrap_or_default(),
        PortCap::WRITE | PortCap::SUBS_WRITE,
        PortType::MIDI_GENERIC | PortType::APPLICATION,
    ) {
        Ok(p) => p,
        Err(err) => {
            drop(ready_tx.send(Err(format!("failed to create ALSA MIDI port: {err}"))));
            return;
        }
    };
    let my_client = seq.client_id().unwrap_or(-1);
    tracing::info!(client = my_client, port, "ALSA MIDI sequencer port ready");

    // Subscribe to System Announce (0:1) for MIDI hotplug events.
    if let Ok(sub) = PortSubscribe::empty() {
        sub.set_sender(Addr { client: 0, port: 1 });
        sub.set_dest(Addr {
            client: my_client,
            port,
        });
        if let Err(err) = seq.subscribe_port(&sub) {
            tracing::debug!(error = %err, "failed to subscribe to ALSA System Announce");
        }
    }

    subscribe_all_midi_ports(&seq, my_client, port);
    drop(ready_tx.send(Ok(())));

    let mut input = seq.input();
    loop {
        match input.event_input() {
            Ok(ev) => {
                let ev_type = ev.get_type();
                if ev_type == EventType::PortStart {
                    subscribe_all_midi_ports(&seq, my_client, port);
                    continue;
                }
                let parsed = if ev_type == EventType::Controller {
                    ev.get_data::<alsa::seq::EvCtrl>()
                        .map(|c| MidiEvent::ControlChange {
                            channel: c.channel & 0x0F,
                            cc: u8::try_from(c.param & 0x7F).unwrap_or(0),
                            value: u8::try_from(c.value.clamp(0, 127)).unwrap_or(0),
                        })
                } else if ev_type == EventType::Noteon {
                    ev.get_data::<alsa::seq::EvNote>().and_then(|n| {
                        (n.velocity > 0).then_some(MidiEvent::NoteOn {
                            channel: n.channel & 0x0F,
                            note: n.note & 0x7F,
                            velocity: n.velocity & 0x7F,
                        })
                    })
                } else {
                    None
                };
                if let Some(midi_ev) = parsed
                    && tx.send(midi_ev).is_err()
                {
                    break;
                }
            }
            Err(err) => {
                let code = err.errno();
                // Retry on queue overflow (ENOSPC=28), EINTR=4, EAGAIN=11.
                if matches!(code, 4 | 11 | 28) {
                    tracing::debug!(
                        errno = code,
                        "recoverable ALSA MIDI input error; continuing"
                    );
                    continue;
                }
                tracing::warn!(error = %err, "ALSA MIDI input read failed");
                break;
            }
        }
    }
}

#[cfg(feature = "alsa-midi")]
fn subscribe_all_midi_ports(seq: &alsa::seq::Seq, my_client: i32, my_port: i32) {
    use alsa::seq::{Addr, PortCap, PortSubscribe};
    for client_info in alsa::seq::ClientIter::new(seq) {
        let cid = client_info.get_client();
        if cid == my_client || cid == 0 {
            continue;
        }
        for port_info in alsa::seq::PortIter::new(seq, cid) {
            let cap = port_info.get_capability();
            if cap.contains(PortCap::READ | PortCap::SUBS_READ)
                && let Ok(sub) = PortSubscribe::empty()
            {
                sub.set_sender(Addr {
                    client: cid,
                    port: port_info.get_port(),
                });
                sub.set_dest(Addr {
                    client: my_client,
                    port: my_port,
                });
                if let Err(err) = seq.subscribe_port(&sub) {
                    tracing::debug!(error = %err, client = cid, "skipped ALSA MIDI port subscription");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pickup_tracker_prevents_jump_until_physical_crosses_software() {
        let mut tracker = PickupTracker::default();
        assert!(!tracker.update(0, 0.2, 0.8));
        assert!(!tracker.update(0, 0.5, 0.8));
        assert!(tracker.update(0, 0.85, 0.8));
        assert!(tracker.update(0, 0.4, 0.85));

        tracker.invalidate_all();
        assert!(!tracker.update(0, 0.41, 0.9));
    }

    #[test]
    fn midi_bytes_decode_cc_and_note_on() {
        assert_eq!(
            MidiEvent::from_bytes(&[0xB2, 7, 64]),
            Some(MidiEvent::ControlChange {
                channel: 2,
                cc: 7,
                value: 64,
            })
        );
        assert_eq!(
            MidiEvent::from_bytes(&[0x90, 60, 100]),
            Some(MidiEvent::NoteOn {
                channel: 0,
                note: 60,
                velocity: 100,
            })
        );
        assert_eq!(MidiEvent::from_bytes(&[0x90, 60, 0]), None);
    }
}
