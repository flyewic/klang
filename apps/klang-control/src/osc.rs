//! Pure-Rust OSC 1.0 UDP packet decoder (messages + `#bundle`) and async Tokio listener.
//!
//! Supported OSC addresses:
//! - `/klang/gain/<target>` with `f32`/`i32` dB argument
//! - `/klang/fader/<target>` with normalized `0.0..=1.0` `f32`/`i32` argument (`-60..=0 dB`)
//! - `/klang/mute/<target>` (no arg = toggle, `0`/`F` = disable, `1`/`T` = enable)
//! - `/klang/solo/<target>` (no arg = toggle, `0`/`F` = disable, `1`/`T` = enable)
//! - `/klang/mono/<target>` (no arg = toggle, `0`/`F` = disable, `1`/`T` = enable)
//! - `/klang/profile/<name>`
//! - `/klang/undo`
//! - `/klang/redo`

use anyhow::{Context as _, Result};
use klang_protocol::ToggleAction;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tracing::{debug, info, warn};

use crate::dispatch::ControlAction;

/// Maximum OSC messages decoded from a single UDP packet (prevents bundle-bomb amplification).
const MAX_MESSAGES_PER_PACKET: usize = 32;

/// Decoded OSC 1.0 argument value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OscArg {
    Float(f32),
    Int(i32),
    Bool(bool),
    Ignored,
}

/// Decoded OSC 1.0 message.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OscMessage {
    pub(crate) address: String,
    pub(crate) args: Vec<OscArg>,
}

/// Decodes one OSC 1.0 packet (either a single message or a `#bundle` of nested messages).
pub(crate) fn decode_osc_packet(bytes: &[u8]) -> Vec<OscMessage> {
    let mut out = Vec::new();
    decode_packet_into(bytes, &mut out, 0);
    out
}

fn decode_packet_into(bytes: &[u8], out: &mut Vec<OscMessage>, depth: usize) {
    if depth > 4 || out.len() >= MAX_MESSAGES_PER_PACKET {
        return;
    }
    if bytes.starts_with(b"#bundle\0") {
        // Skip "#bundle\0" (8 bytes) + 8-byte NTP timetag = 16 bytes.
        let mut rest = bytes.get(16..).unwrap_or(&[]);
        while rest.len() >= 4 && out.len() < MAX_MESSAGES_PER_PACKET {
            let Ok(len_bytes): Result<[u8; 4], _> = rest.get(..4).unwrap_or(&[]).try_into() else {
                break;
            };
            let raw_len = i32::from_be_bytes(len_bytes);
            if raw_len <= 0 {
                break;
            }
            let Ok(elem_len) = usize::try_from(raw_len) else {
                break;
            };
            rest = rest.get(4..).unwrap_or(&[]);
            let Some(elem) = rest.get(..elem_len) else {
                break;
            };
            decode_packet_into(elem, out, depth + 1);
            rest = rest.get(elem_len..).unwrap_or(&[]);
        }
        return;
    }
    if let Some(msg) = decode_osc_message(bytes) {
        out.push(msg);
    }
}

fn decode_osc_message(bytes: &[u8]) -> Option<OscMessage> {
    let (address, rest) = read_osc_string(bytes)?;
    if !address.starts_with('/') {
        return None;
    }
    let Some((tags, mut arg_bytes)) = read_osc_string(rest) else {
        return Some(OscMessage {
            address: address.to_owned(),
            args: Vec::new(),
        });
    };
    let tag_chars = tags.strip_prefix(',')?;
    let mut args = Vec::new();
    for tag in tag_chars.chars() {
        match tag {
            'f' => {
                let raw: [u8; 4] = arg_bytes.get(..4)?.try_into().ok()?;
                arg_bytes = arg_bytes.get(4..)?;
                args.push(OscArg::Float(f32::from_be_bytes(raw)));
            }
            'i' => {
                let raw: [u8; 4] = arg_bytes.get(..4)?.try_into().ok()?;
                arg_bytes = arg_bytes.get(4..)?;
                args.push(OscArg::Int(i32::from_be_bytes(raw)));
            }
            'T' => args.push(OscArg::Bool(true)),
            'F' => args.push(OscArg::Bool(false)),
            'N' | 'I' => args.push(OscArg::Ignored),
            'd' | 'h' | 't' => {
                arg_bytes = arg_bytes.get(8..)?;
                args.push(OscArg::Ignored);
            }
            's' | 'S' => {
                let (_, next) = read_osc_string(arg_bytes)?;
                arg_bytes = next;
                args.push(OscArg::Ignored);
            }
            _ => return None,
        }
    }
    Some(OscMessage {
        address: address.to_owned(),
        args,
    })
}

fn read_osc_string(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let nul = bytes.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(bytes.get(..nul)?).ok()?;
    let padded = (nul + 4) & !3;
    let rest = bytes.get(padded..)?;
    Some((s, rest))
}

fn osc_toggle_action(args: &[OscArg]) -> ToggleAction {
    match args.first() {
        Some(OscArg::Bool(true)) => ToggleAction::Enable,
        Some(OscArg::Bool(false)) => ToggleAction::Disable,
        Some(OscArg::Int(v)) => {
            if *v != 0 {
                ToggleAction::Enable
            } else {
                ToggleAction::Disable
            }
        }
        Some(OscArg::Float(v)) if v.is_finite() => {
            if *v >= 0.5 {
                ToggleAction::Enable
            } else {
                ToggleAction::Disable
            }
        }
        Some(OscArg::Float(_) | OscArg::Ignored) | None => ToggleAction::Toggle,
    }
}

/// Maps a decoded [`OscMessage`] into a [`ControlAction`].
pub(crate) fn map_osc_message(msg: &OscMessage) -> Option<ControlAction> {
    let rest = msg.address.strip_prefix("/klang/")?;
    if rest == "undo" {
        return Some(ControlAction::Undo);
    }
    if rest == "redo" {
        return Some(ControlAction::Redo);
    }
    let (verb, target) = rest.split_once('/')?;
    if target.is_empty() {
        return None;
    }
    match verb {
        "gain" => {
            let db = match msg.args.first()? {
                OscArg::Float(v) if v.is_finite() => v.clamp(-96.0, 18.0),
                OscArg::Int(v) => {
                    #[expect(
                        clippy::as_conversions,
                        clippy::cast_precision_loss,
                        reason = "clamped small integer dB"
                    )]
                    let f = (*v).clamp(-96, 18) as f32;
                    f
                }
                OscArg::Float(_) | OscArg::Bool(_) | OscArg::Ignored => return None,
            };
            Some(ControlAction::SetGain {
                target: target.to_owned(),
                gain_db: db,
            })
        }
        "fader" => {
            let norm = match msg.args.first()? {
                OscArg::Float(v) if v.is_finite() => v.clamp(0.0, 1.0),
                OscArg::Int(v) => {
                    if *v > 0 {
                        1.0
                    } else {
                        0.0
                    }
                }
                OscArg::Float(_) | OscArg::Bool(_) | OscArg::Ignored => return None,
            };
            Some(ControlAction::SetGain {
                target: target.to_owned(),
                gain_db: -60.0 + norm * 60.0,
            })
        }
        "mute" => Some(ControlAction::SetMute {
            target: target.to_owned(),
            action: osc_toggle_action(&msg.args),
        }),
        "solo" => Some(ControlAction::SetSolo {
            target: target.to_owned(),
            action: osc_toggle_action(&msg.args),
        }),
        "mono" => Some(ControlAction::SetMono {
            target: target.to_owned(),
            action: osc_toggle_action(&msg.args),
        }),
        "profile" => Some(ControlAction::LoadProfile {
            name: target.to_owned(),
        }),
        _ => None,
    }
}

/// Binds a UDP socket at `bind_addr` and forwards decoded OSC actions into `tx`.
pub(crate) async fn serve_osc(bind_addr: &str, tx: mpsc::Sender<ControlAction>) -> Result<()> {
    let socket = UdpSocket::bind(bind_addr)
        .await
        .with_context(|| format!("binding OSC UDP socket on {bind_addr}"))?;
    info!(addr = %socket.local_addr()?, "klang-control OSC listener ready");

    let mut buf = [0_u8; 4096];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, peer)) => {
                let Some(slice) = buf.get(..n) else {
                    continue;
                };
                for msg in decode_osc_packet(slice) {
                    if let Some(action) = map_osc_message(&msg) {
                        debug!(%peer, address = %msg.address, ?action, "OSC action");
                        match tx.try_send(action) {
                            Ok(()) => {}
                            Err(TrySendError::Full(_)) => {
                                warn!("action queue full; dropping OSC action");
                            }
                            Err(TrySendError::Closed(_)) => return Ok(()),
                        }
                    }
                }
            }
            Err(err) => {
                warn!(error = %err, "OSC UDP recv error");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_osc_str(s: &str, out: &mut Vec<u8>) {
        out.extend_from_slice(s.as_bytes());
        out.push(0);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    #[test]
    fn decodes_osc_gain_explicit_mute_and_bundles() {
        let mut gain_pkt = Vec::new();
        encode_osc_str("/klang/gain/music", &mut gain_pkt);
        encode_osc_str(",f", &mut gain_pkt);
        gain_pkt.extend_from_slice(&(-6.5_f32).to_be_bytes());

        let msgs = decode_osc_packet(&gain_pkt);
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            map_osc_message(&msgs[0]),
            Some(ControlAction::SetGain {
                target: "music".to_owned(),
                gain_db: -6.5,
            })
        );

        let mut mute_on = Vec::new();
        encode_osc_str("/klang/mute/mic", &mut mute_on);
        encode_osc_str(",i", &mut mute_on);
        mute_on.extend_from_slice(&1_i32.to_be_bytes());

        // Wrap both messages in an OSC #bundle.
        let mut bundle = Vec::new();
        bundle.extend_from_slice(b"#bundle\0");
        bundle.extend_from_slice(&0_u64.to_be_bytes());
        bundle.extend_from_slice(&i32::try_from(gain_pkt.len()).unwrap().to_be_bytes());
        bundle.extend_from_slice(&gain_pkt);
        bundle.extend_from_slice(&i32::try_from(mute_on.len()).unwrap().to_be_bytes());
        bundle.extend_from_slice(&mute_on);

        let bundled = decode_osc_packet(&bundle);
        assert_eq!(bundled.len(), 2);
        assert_eq!(
            map_osc_message(&bundled[1]),
            Some(ControlAction::SetMute {
                target: "mic".to_owned(),
                action: ToggleAction::Enable,
            })
        );
    }

    #[test]
    fn maps_solo_mono_profile_undo_redo_and_rejects_nan() {
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/solo/game".to_owned(),
                args: vec![OscArg::Bool(true)],
            }),
            Some(ControlAction::SetSolo {
                target: "game".to_owned(),
                action: ToggleAction::Enable,
            })
        );
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/mono/mic".to_owned(),
                args: vec![],
            }),
            Some(ControlAction::SetMono {
                target: "mic".to_owned(),
                action: ToggleAction::Toggle,
            })
        );
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/profile/streaming".to_owned(),
                args: vec![],
            }),
            Some(ControlAction::LoadProfile {
                name: "streaming".to_owned(),
            })
        );
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/undo".to_owned(),
                args: vec![],
            }),
            Some(ControlAction::Undo)
        );
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/redo".to_owned(),
                args: vec![],
            }),
            Some(ControlAction::Redo)
        );
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/gain/music".to_owned(),
                args: vec![OscArg::Float(f32::NAN)],
            }),
            None
        );
        assert_eq!(
            map_osc_message(&OscMessage {
                address: "/klang/fader/music".to_owned(),
                args: vec![OscArg::Float(f32::INFINITY)],
            }),
            None
        );
    }

    #[test]
    fn rejects_negative_bundle_lengths_and_truncated_strings() {
        // Negative element length must break out immediately instead of spinning.
        let mut bad_bundle = Vec::new();
        bad_bundle.extend_from_slice(b"#bundle\0");
        bad_bundle.extend_from_slice(&0_u64.to_be_bytes());
        bad_bundle.extend_from_slice(&(-4_i32).to_be_bytes());
        bad_bundle.extend_from_slice(&[0_u8; 16]);
        assert_eq!(decode_osc_packet(&bad_bundle), Vec::new());

        // Zero element length must also break out immediately.
        let mut zero_bundle = Vec::new();
        zero_bundle.extend_from_slice(b"#bundle\0");
        zero_bundle.extend_from_slice(&0_u64.to_be_bytes());
        zero_bundle.extend_from_slice(&0_i32.to_be_bytes());
        assert_eq!(decode_osc_packet(&zero_bundle), Vec::new());

        // Truncated (unpadded to 4-byte boundary) address string must be rejected.
        assert_eq!(decode_osc_packet(b"/klang/undo\0").len(), 1);
        assert_eq!(decode_osc_packet(b"/a\0"), Vec::new());
    }
}
