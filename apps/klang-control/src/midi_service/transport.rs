//! ALSA MIDI sequencer transport thread with hotplug discovery and selective port subscription.

use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;

use tokio::sync::mpsc as tokio_mpsc;

use crate::midi_service::router::MidiMessage;

/// A discovered hardware or virtual MIDI input port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawMidiPort {
    /// Port address identifier (e.g. `"20:0"`).
    pub id: String,
    /// Human-readable display name (e.g. `"SZ-MINICONTROL MIDI 1"`).
    pub name: String,
}

/// Event emitted from the MIDI transport thread to the async `MidiHost` actor.
#[derive(Debug, Clone)]
pub(crate) enum MidiTransportEvent {
    /// Available MIDI input ports changed (startup or hotplug).
    PortsChanged(Vec<RawMidiPort>),
    /// Incoming MIDI message on a subscribed port.
    Message {
        port_id: String,
        port_name: String,
        message: MidiMessage,
    },
}

/// Command sent from the async `MidiHost` actor to the MIDI transport thread.
#[derive(Debug)]
pub(crate) enum MidiTransportCommand {
    /// Reconcile subscribed ALSA ports against `enabled_names`.
    SyncEnabledPorts(Vec<String>),
    /// Send a message to the named port (surface LED/ring/motor feedback).
    Send {
        port_name: String,
        message: MidiMessage,
    },
    /// Stop the transport thread cleanly.
    Shutdown,
}

/// Handle to a running MIDI transport thread.
#[derive(Debug)]
pub(crate) struct MidiTransportHandle {
    pub cmd_tx: std_mpsc::Sender<MidiTransportCommand>,
    pub join: Option<JoinHandle<()>>,
}

/// Which discovered ALSA MIDI ports the transport subscribes to.
#[derive(Debug, Clone)]
pub(crate) enum PortFilter {
    /// Subscribe to all readable MIDI ports (used by `--learn`).
    All,
    /// Subscribe only to ports whose display name matches an entry in this list.
    Enabled(Vec<String>),
}

impl PortFilter {
    fn includes(&self, port_name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Enabled(names) => names.iter().any(|n| n.eq_ignore_ascii_case(port_name)),
        }
    }
}

/// Starts the ALSA sequencer MIDI transport thread if available.
///
/// Returns `Ok((handle, initial_ports))` when ALSA sequencer opened cleanly, or `Err(reason)` if
/// ALSA sequencer is unavailable on this host (e.g. headless CI or no `snd-seq` kernel module).
#[cfg(feature = "alsa-midi")]
pub(crate) fn spawn_alsa_transport(
    initial_filter: PortFilter,
    event_tx: tokio_mpsc::UnboundedSender<MidiTransportEvent>,
) -> Result<(MidiTransportHandle, Vec<RawMidiPort>), String> {
    let (cmd_tx, cmd_rx) = std_mpsc::channel::<MidiTransportCommand>();
    let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<Vec<RawMidiPort>, String>>(1);

    let join = std::thread::Builder::new()
        .name("klang-control-midi".to_owned())
        .spawn(move || run_alsa_loop(initial_filter, &event_tx, &cmd_rx, &ready_tx))
        .map_err(|err| format!("spawning ALSA MIDI thread: {err}"))?;

    match ready_rx.recv() {
        Ok(Ok(ports)) => Ok((
            MidiTransportHandle {
                cmd_tx,
                join: Some(join),
            },
            ports,
        )),
        Ok(Err(msg)) => {
            drop(join.join());
            Err(msg)
        }
        Err(_) => {
            drop(join.join());
            Err("ALSA MIDI thread exited before initialization".to_owned())
        }
    }
}

#[cfg(not(feature = "alsa-midi"))]
pub(crate) fn spawn_alsa_transport(
    _initial_filter: PortFilter,
    _event_tx: tokio_mpsc::UnboundedSender<MidiTransportEvent>,
) -> Result<(MidiTransportHandle, Vec<RawMidiPort>), String> {
    Err("klang-control built without `alsa-midi` feature".to_owned())
}

#[cfg(feature = "alsa-midi")]
#[expect(
    clippy::too_many_lines,
    reason = "single blocking ALSA sequencer event loop"
)]
fn run_alsa_loop(
    mut filter: PortFilter,
    event_tx: &tokio_mpsc::UnboundedSender<MidiTransportEvent>,
    cmd_rx: &std_mpsc::Receiver<MidiTransportCommand>,
    ready_tx: &std_mpsc::SyncSender<Result<Vec<RawMidiPort>, String>>,
) {
    use std::collections::{HashMap, HashSet};
    use std::ffi::CString;

    use alsa::poll::Descriptors as _;
    use alsa::seq::{Addr, EventType, PortCap, PortSubscribe, PortType, Seq};
    use tracing::{debug, info, warn};

    // Duplex: capture for controller input, playback for surface feedback output.
    let seq = match Seq::open(None, None, true) {
        Ok(s) => s,
        Err(err) => {
            drop(ready_tx.send(Err(format!("ALSA sequencer unavailable: {err}"))));
            return;
        }
    };
    if let Ok(name) = CString::new("klang-control")
        && let Err(err) = seq.set_client_name(&name)
    {
        debug!(error = %err, "failed to set ALSA MIDI client name");
    }
    let my_port = match seq.create_simple_port(
        &CString::new("midi-in").unwrap_or_default(),
        PortCap::WRITE | PortCap::SUBS_WRITE,
        PortType::MIDI_GENERIC | PortType::APPLICATION,
    ) {
        Ok(p) => p,
        Err(err) => {
            drop(ready_tx.send(Err(format!("creating ALSA MIDI port: {err}"))));
            return;
        }
    };
    let out_port = match seq.create_simple_port(
        &CString::new("feedback-out").unwrap_or_default(),
        PortCap::READ | PortCap::SUBS_READ,
        PortType::MIDI_GENERIC | PortType::APPLICATION,
    ) {
        Ok(p) => Some(p),
        Err(err) => {
            debug!(error = %err, "creating ALSA MIDI feedback port failed; feedback disabled");
            None
        }
    };
    let my_client = seq.client_id().unwrap_or(-1);
    info!(
        client = my_client,
        port = my_port,
        "klang-control ALSA MIDI sequencer ready"
    );

    // Subscribe to System Announce (0:1) for MIDI port hotplug notifications.
    if let Ok(sub) = PortSubscribe::empty() {
        sub.set_sender(Addr { client: 0, port: 1 });
        sub.set_dest(Addr {
            client: my_client,
            port: my_port,
        });
        if let Err(err) = seq.subscribe_port(&sub) {
            debug!(error = %err, "failed to subscribe to ALSA System Announce");
        }
    }

    let mut ports = discover_ports(&seq, my_client);
    let mut subscribed: HashSet<String> = HashSet::new();
    let mut id_to_name: HashMap<String, String> = HashMap::new();
    reconcile_subscriptions(
        &seq,
        my_client,
        my_port,
        &ports,
        &filter,
        &mut subscribed,
        &mut id_to_name,
    );

    drop(ready_tx.send(Ok(ports.clone())));

    let mut input = seq.input();
    let mut fds = (&seq, Some(alsa::Direction::Capture))
        .get()
        .unwrap_or_default();

    loop {
        // Process pending commands from the async actor.
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                MidiTransportCommand::SyncEnabledPorts(next) => {
                    filter = PortFilter::Enabled(next);
                    ports = discover_ports(&seq, my_client);
                    reconcile_subscriptions(
                        &seq,
                        my_client,
                        my_port,
                        &ports,
                        &filter,
                        &mut subscribed,
                        &mut id_to_name,
                    );
                    if event_tx
                        .send(MidiTransportEvent::PortsChanged(ports.clone()))
                        .is_err()
                    {
                        should_exit = true;
                        break;
                    }
                }
                MidiTransportCommand::Send { port_name, message } => {
                    if let Some(out) = out_port
                        && let Some(addr) = ports
                            .iter()
                            .find(|p| p.name.eq_ignore_ascii_case(&port_name))
                            .and_then(|p| parse_port_addr(&p.id))
                    {
                        send_alsa_event(
                            &seq,
                            out,
                            Addr {
                                client: addr.0,
                                port: addr.1,
                            },
                            message,
                        );
                    }
                }
                MidiTransportCommand::Shutdown => {
                    should_exit = true;
                    break;
                }
            }
        }
        if should_exit {
            break;
        }

        // Wait up to 50 ms for ALSA sequencer events so commands/shutdown stay responsive.
        if fds.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        } else if let Err(err) = alsa::poll::poll(&mut fds, 50) {
            debug!(error = %err, "ALSA MIDI poll returned error");
        }

        // Drain all queued ALSA events (non-blocking mode).
        loop {
            match input.event_input() {
                Ok(ev) => {
                    let ev_type = ev.get_type();
                    if matches!(
                        ev_type,
                        EventType::PortStart
                            | EventType::PortExit
                            | EventType::ClientStart
                            | EventType::ClientExit
                    ) {
                        ports = discover_ports(&seq, my_client);
                        reconcile_subscriptions(
                            &seq,
                            my_client,
                            my_port,
                            &ports,
                            &filter,
                            &mut subscribed,
                            &mut id_to_name,
                        );
                        if event_tx
                            .send(MidiTransportEvent::PortsChanged(ports.clone()))
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }

                    let src = ev.get_source();
                    let port_id = format!("{}:{}", src.client, src.port);
                    if !subscribed.contains(&port_id) {
                        continue;
                    }
                    let Some(message) = decode_alsa_event(&ev) else {
                        continue;
                    };
                    let port_name = id_to_name
                        .get(&port_id)
                        .cloned()
                        .unwrap_or_else(|| port_id.clone());
                    if event_tx
                        .send(MidiTransportEvent::Message {
                            port_id,
                            port_name,
                            message,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                Err(err) => {
                    let code = err.errno();
                    // EAGAIN=11 means no more buffered events right now.
                    if code == 11 {
                        break;
                    }
                    // EINTR=4, ENOSPC=28 are recoverable.
                    if matches!(code, 4 | 28) {
                        debug!(errno = code, "recoverable ALSA MIDI input error");
                        continue;
                    }
                    warn!(error = %err, "ALSA MIDI input read failed");
                    return;
                }
            }
        }
    }
}

#[cfg(feature = "alsa-midi")]
fn discover_ports(seq: &alsa::seq::Seq, my_client: i32) -> Vec<RawMidiPort> {
    use alsa::seq::{ClientIter, PortCap, PortIter};

    let mut ports = Vec::new();
    for client_info in ClientIter::new(seq) {
        let cid = client_info.get_client();
        if cid == my_client || cid == 0 {
            continue;
        }
        let client_name = client_info.get_name().unwrap_or("MIDI").trim().to_owned();
        // Skip PipeWire's generic Midi-Bridge system passthrough ports that duplicate hardware?
        // Keep all readable ports so users can pick any controller or virtual MIDI device.
        for port_info in PortIter::new(seq, cid) {
            let cap = port_info.get_capability();
            if !cap.contains(PortCap::READ | PortCap::SUBS_READ) {
                continue;
            }
            let pid = port_info.get_port();
            let port_name = port_info.get_name().unwrap_or("Port").trim().to_owned();
            let display = if port_name
                .to_ascii_lowercase()
                .starts_with(&client_name.to_ascii_lowercase())
            {
                port_name
            } else {
                format!("{client_name} · {port_name}")
            };
            ports.push(RawMidiPort {
                id: format!("{cid}:{pid}"),
                name: display,
            });
        }
    }
    ports
}

#[cfg(feature = "alsa-midi")]
fn reconcile_subscriptions(
    seq: &alsa::seq::Seq,
    my_client: i32,
    my_port: i32,
    ports: &[RawMidiPort],
    filter: &PortFilter,
    subscribed: &mut std::collections::HashSet<String>,
    id_to_name: &mut std::collections::HashMap<String, String>,
) {
    use alsa::seq::{Addr, PortSubscribe};
    use tracing::debug;

    id_to_name.clear();
    let mut desired: std::collections::HashSet<String> = std::collections::HashSet::new();
    for port in ports {
        id_to_name.insert(port.id.clone(), port.name.clone());
        if filter.includes(&port.name) {
            desired.insert(port.id.clone());
        }
    }

    // Unsubscribe removed or disabled ports.
    let to_remove: Vec<String> = subscribed
        .iter()
        .filter(|id| !desired.contains(*id))
        .cloned()
        .collect();
    for id in to_remove {
        if let Some((cid, pid)) = parse_port_addr(&id)
            && let Err(err) = seq.unsubscribe_port(
                Addr {
                    client: cid,
                    port: pid,
                },
                Addr {
                    client: my_client,
                    port: my_port,
                },
            )
        {
            debug!(error = %err, port = %id, "failed to unsubscribe ALSA MIDI port");
        }
        subscribed.remove(&id);
    }

    // Subscribe newly enabled or hotplugged ports.
    for id in desired {
        if subscribed.contains(&id) {
            continue;
        }
        let Some((cid, pid)) = parse_port_addr(&id) else {
            continue;
        };
        if let Ok(sub) = PortSubscribe::empty() {
            sub.set_sender(Addr {
                client: cid,
                port: pid,
            });
            sub.set_dest(Addr {
                client: my_client,
                port: my_port,
            });
            match seq.subscribe_port(&sub) {
                Ok(()) => {
                    subscribed.insert(id);
                }
                Err(err) => {
                    debug!(error = %err, port = %id, "failed to subscribe to ALSA MIDI port");
                }
            }
        }
    }
}

#[cfg(feature = "alsa-midi")]
fn parse_port_addr(id: &str) -> Option<(i32, i32)> {
    let (c, p) = id.split_once(':')?;
    Some((c.parse().ok()?, p.parse().ok()?))
}

/// Sends one channel voice message directly (unqueued) from `out_port` to `dest`.
#[cfg(feature = "alsa-midi")]
fn send_alsa_event(
    seq: &alsa::seq::Seq,
    out_port: i32,
    dest: alsa::seq::Addr,
    message: MidiMessage,
) {
    use alsa::seq::{EvCtrl, EvNote, Event, EventType};

    let mut ev = match message {
        MidiMessage::ControlChange {
            channel,
            controller,
            value,
        } => Event::new(
            EventType::Controller,
            &EvCtrl {
                channel,
                param: u32::from(controller),
                value: i32::from(value),
            },
        ),
        MidiMessage::NoteOn {
            channel,
            note,
            velocity,
        } => Event::new(
            EventType::Noteon,
            &EvNote {
                channel,
                note,
                velocity,
                off_velocity: 0,
                duration: 0,
            },
        ),
        MidiMessage::NoteOff {
            channel,
            note,
            velocity,
        } => Event::new(
            EventType::Noteoff,
            &EvNote {
                channel,
                note,
                velocity,
                off_velocity: 0,
                duration: 0,
            },
        ),
        MidiMessage::ProgramChange { .. } | MidiMessage::PitchBend { .. } => return,
    };
    ev.set_source(out_port);
    ev.set_dest(dest);
    ev.set_direct();
    if let Err(err) = seq.event_output_direct(&mut ev) {
        tracing::debug!(error = %err, "sending MIDI feedback failed");
    }
}

#[cfg(feature = "alsa-midi")]
fn decode_alsa_event(ev: &alsa::seq::Event<'_>) -> Option<MidiMessage> {
    use alsa::seq::EventType;

    let ev_type = ev.get_type();
    if ev_type == EventType::Controller {
        ev.get_data::<alsa::seq::EvCtrl>()
            .map(|c| MidiMessage::ControlChange {
                channel: c.channel & 0x0F,
                controller: u8::try_from(c.param & 0x7F).unwrap_or(0),
                value: u8::try_from(c.value.clamp(0, 127)).unwrap_or(0),
            })
    } else if ev_type == EventType::Noteon {
        ev.get_data::<alsa::seq::EvNote>().map(|n| {
            let vel = n.velocity & 0x7F;
            if vel == 0 {
                MidiMessage::NoteOff {
                    channel: n.channel & 0x0F,
                    note: n.note & 0x7F,
                    velocity: 0,
                }
            } else {
                MidiMessage::NoteOn {
                    channel: n.channel & 0x0F,
                    note: n.note & 0x7F,
                    velocity: vel,
                }
            }
        })
    } else if ev_type == EventType::Noteoff {
        ev.get_data::<alsa::seq::EvNote>()
            .map(|n| MidiMessage::NoteOff {
                channel: n.channel & 0x0F,
                note: n.note & 0x7F,
                velocity: n.velocity & 0x7F,
            })
    } else if ev_type == EventType::Pgmchange {
        ev.get_data::<alsa::seq::EvCtrl>()
            .map(|c| MidiMessage::ProgramChange {
                channel: c.channel & 0x0F,
                program: u8::try_from(c.value.clamp(0, 127)).unwrap_or(0),
            })
    } else if ev_type == EventType::Pitchbend {
        ev.get_data::<alsa::seq::EvCtrl>()
            .map(|c| MidiMessage::PitchBend {
                channel: c.channel & 0x0F,
                value: i16::try_from(c.value.clamp(-8192, 8191)).unwrap_or(0),
            })
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_port_filter_matches_names_case_insensitively() {
        let filter = PortFilter::Enabled(vec!["Studio Controller MIDI 1".to_owned()]);
        assert!(filter.includes("studio controller midi 1"));
        assert!(filter.includes("STUDIO CONTROLLER MIDI 1"));
        assert!(!filter.includes("Other Controller MIDI 1"));
        assert!(PortFilter::All.includes("anything"));
    }
}
