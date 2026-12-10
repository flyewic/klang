//! Compact little-endian binary telemetry codec for `telemetry.sock`.
//!
//! Wire layout (matches `docs/protocol.md`):
//! - Header (12 bytes): `magic: u16 (0x4B4C)`, `version: u8 (1)`, `flags: u8`,
//!   `seq: u32`, `node_count: u16`, `fft_bins: u16`
//! - Meter records (24 bytes × `node_count`): `node_id: u32`, `peak_l_db: f32`,
//!   `peak_r_db: f32`, `rms_l_db: f32`, `rms_r_db: f32`, `gr_db: f32`
//! - Optional FFT payload (4 bytes × `fft_bins`): `[f32; fft_bins]`

use std::io::{Read, Write};

use crate::error::{ProtocolError, Result};
use crate::types::NodeId;

/// Binary magic header (`"KL"` = `0x4B4C`, little-endian).
pub const TELEMETRY_MAGIC: u16 = 0x4B4C;

/// Current binary telemetry frame version (`1`).
pub const TELEMETRY_VERSION: u8 = 1;

/// Header flag bit indicating that FFT spectrum bins follow the meter records.
pub const FLAG_HAS_FFT: u8 = 0x01;

/// Fixed telemetry frame header size in bytes.
pub const TELEMETRY_HEADER_BYTES: usize = 12;

/// Fixed size of a single [`MeterRecord`] in bytes.
pub const METER_RECORD_BYTES: usize = 24;

/// Fixed size of a [`TelemetrySubscribe`] request in bytes.
pub const TELEMETRY_SUBSCRIBE_BYTES: usize = 8;

/// Upper bound on meter records per frame to prevent unbounded allocations.
pub const MAX_TELEMETRY_NODES: u16 = 1024;

/// Upper bound on FFT bins per frame to prevent unbounded allocations.
pub const MAX_FFT_BINS: u16 = 4096;

/// Client subscription header sent upon connecting to `telemetry.sock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetrySubscribe {
    /// Requested telemetry frame rate in Hz (e.g. `30` or `60`).
    pub fps: u8,
    /// Optional single node ID for live FFT spectrum bins (`None` = meters only).
    pub fft_node_id: Option<NodeId>,
}

impl TelemetrySubscribe {
    /// Encodes this subscription header into an 8-byte little-endian array.
    pub fn encode(self) -> [u8; TELEMETRY_SUBSCRIBE_BYTES] {
        let mut out = [0_u8; TELEMETRY_SUBSCRIBE_BYTES];
        let magic = TELEMETRY_MAGIC.to_le_bytes();
        let node = self.fft_node_id.map_or(0_u32, |id| id.0).to_le_bytes();
        out[0] = magic[0];
        out[1] = magic[1];
        out[2] = TELEMETRY_VERSION;
        out[3] = self.fps;
        out[4] = node[0];
        out[5] = node[1];
        out[6] = node[2];
        out[7] = node[3];
        out
    }

    /// Decodes an 8-byte subscription header.
    ///
    /// # Errors
    /// Returns [`ProtocolError::InvalidTelemetryMagic`],
    /// [`ProtocolError::UnsupportedTelemetryVersion`], or [`ProtocolError::InvalidValue`].
    pub fn decode(bytes: [u8; TELEMETRY_SUBSCRIBE_BYTES]) -> Result<Self> {
        let magic = u16::from_le_bytes([bytes[0], bytes[1]]);
        if magic != TELEMETRY_MAGIC {
            return Err(ProtocolError::InvalidTelemetryMagic {
                found: magic,
                expected: TELEMETRY_MAGIC,
            });
        }
        let version = bytes[2];
        if version != TELEMETRY_VERSION {
            return Err(ProtocolError::UnsupportedTelemetryVersion {
                found: version,
                expected: TELEMETRY_VERSION,
            });
        }
        let fps = bytes[3];
        if fps == 0 {
            return Err(ProtocolError::InvalidValue {
                field: "fps",
                reason: "telemetry fps must be >= 1".to_owned(),
            });
        }
        let raw_node = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let fft_node_id = if raw_node == 0 {
            None
        } else {
            Some(NodeId(raw_node))
        };
        Ok(Self { fps, fft_node_id })
    }
}

/// Stereo Peak/RMS and gain-reduction meter record for one node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterRecord {
    /// PipeWire node ID.
    pub node_id: NodeId,
    /// Left channel peak level in dBFS.
    pub peak_l_db: f32,
    /// Right channel peak level in dBFS.
    pub peak_r_db: f32,
    /// Left channel RMS level in dBFS.
    pub rms_l_db: f32,
    /// Right channel RMS level in dBFS.
    pub rms_r_db: f32,
    /// Dynamics gain reduction in dB (`<= 0.0`, or `0.0` if none).
    pub gr_db: f32,
}

/// Parsed and validated 12-byte binary telemetry frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryHeader {
    /// Monotonic frame sequence number.
    pub seq: u32,
    /// Number of [`MeterRecord`] entries following the header.
    pub node_count: u16,
    /// Number of `f32` FFT magnitude bins following the meter records.
    pub fft_bins: u16,
}

impl TelemetryHeader {
    /// Returns the exact payload length in bytes (meter records + FFT bins).
    pub fn payload_bytes(self) -> usize {
        usize::from(self.node_count) * METER_RECORD_BYTES + usize::from(self.fft_bins) * 4
    }
}

/// One binary telemetry frame streamed from `klangd` over `telemetry.sock`.
#[derive(Debug, Clone, PartialEq)]
pub struct TelemetryFrame {
    /// Monotonic frame sequence number.
    pub seq: u32,
    /// Per-node stereo meter readings.
    pub meters: Vec<MeterRecord>,
    /// Optional log-spaced FFT magnitudes in dBFS for the inspected node.
    pub fft_bins: Vec<f32>,
}

/// Encodes `frame` into `out` (appending little-endian bytes).
///
/// # Errors
/// Returns [`ProtocolError::InvalidValue`] if `meters` exceeds [`MAX_TELEMETRY_NODES`] or
/// `fft_bins` exceeds [`MAX_FFT_BINS`].
pub fn encode_telemetry_frame(frame: &TelemetryFrame, out: &mut Vec<u8>) -> Result<()> {
    let node_count =
        u16::try_from(frame.meters.len()).map_err(|_err| ProtocolError::InvalidValue {
            field: "meters",
            reason: format!("node count {} exceeds u16::MAX", frame.meters.len()),
        })?;
    if node_count > MAX_TELEMETRY_NODES {
        return Err(ProtocolError::InvalidValue {
            field: "meters",
            reason: format!("node count {node_count} exceeds max {MAX_TELEMETRY_NODES}"),
        });
    }

    let fft_bins =
        u16::try_from(frame.fft_bins.len()).map_err(|_err| ProtocolError::InvalidValue {
            field: "fft_bins",
            reason: format!("fft_bins count {} exceeds u16::MAX", frame.fft_bins.len()),
        })?;
    if fft_bins > MAX_FFT_BINS {
        return Err(ProtocolError::InvalidValue {
            field: "fft_bins",
            reason: format!("fft_bins count {fft_bins} exceeds max {MAX_FFT_BINS}"),
        });
    }

    let flags = if fft_bins > 0 { FLAG_HAS_FFT } else { 0 };
    let total_bytes = TELEMETRY_HEADER_BYTES
        + usize::from(node_count) * METER_RECORD_BYTES
        + usize::from(fft_bins) * 4;
    out.reserve(total_bytes);

    out.extend_from_slice(&TELEMETRY_MAGIC.to_le_bytes());
    out.push(TELEMETRY_VERSION);
    out.push(flags);
    out.extend_from_slice(&frame.seq.to_le_bytes());
    out.extend_from_slice(&node_count.to_le_bytes());
    out.extend_from_slice(&fft_bins.to_le_bytes());

    for meter in &frame.meters {
        out.extend_from_slice(&meter.node_id.0.to_le_bytes());
        out.extend_from_slice(&meter.peak_l_db.to_le_bytes());
        out.extend_from_slice(&meter.peak_r_db.to_le_bytes());
        out.extend_from_slice(&meter.rms_l_db.to_le_bytes());
        out.extend_from_slice(&meter.rms_r_db.to_le_bytes());
        out.extend_from_slice(&meter.gr_db.to_le_bytes());
    }

    for &bin in &frame.fft_bins {
        out.extend_from_slice(&bin.to_le_bytes());
    }

    Ok(())
}

/// Decodes one [`TelemetryFrame`] from a byte slice.
///
/// # Errors
/// Returns [`ProtocolError`] if the slice is truncated, has bad magic/version,
/// or exceeds bounds.
pub fn decode_telemetry_frame(bytes: &[u8]) -> Result<TelemetryFrame> {
    let header: [u8; TELEMETRY_HEADER_BYTES] = bytes
        .get(..TELEMETRY_HEADER_BYTES)
        .and_then(|slice| slice.try_into().ok())
        .ok_or(ProtocolError::TruncatedTelemetryFrame {
            expected: TELEMETRY_HEADER_BYTES,
            actual: bytes.len(),
        })?;

    let header = parse_telemetry_header(header)?;
    let expected = TELEMETRY_HEADER_BYTES + header.payload_bytes();
    if bytes.len() < expected {
        return Err(ProtocolError::TruncatedTelemetryFrame {
            expected,
            actual: bytes.len(),
        });
    }

    let payload = bytes.get(TELEMETRY_HEADER_BYTES..expected).ok_or(
        ProtocolError::TruncatedTelemetryFrame {
            expected,
            actual: bytes.len(),
        },
    )?;
    decode_telemetry_payload(header, payload)
}

/// Writes one binary [`TelemetryFrame`] to `writer` and flushes.
///
/// # Errors
/// Returns [`ProtocolError`] on encoding or I/O failure.
pub fn write_telemetry_frame<W: Write>(writer: &mut W, frame: &TelemetryFrame) -> Result<()> {
    let mut buf = Vec::new();
    encode_telemetry_frame(frame, &mut buf)?;
    writer.write_all(&buf)?;
    writer.flush()?;
    Ok(())
}

/// Reads and decodes one binary [`TelemetryFrame`] from `reader`.
///
/// # Errors
/// Returns [`ProtocolError::UnexpectedEof`] on clean EOF before the header, or
/// [`ProtocolError`] on malformed headers, truncation, or I/O failure.
pub fn read_telemetry_frame<R: Read>(reader: &mut R) -> Result<TelemetryFrame> {
    let mut header_bytes = [0_u8; TELEMETRY_HEADER_BYTES];
    let header_read = read_up_to(reader, &mut header_bytes)?;
    if header_read == 0 {
        return Err(ProtocolError::UnexpectedEof);
    }
    if header_read < TELEMETRY_HEADER_BYTES {
        return Err(ProtocolError::TruncatedTelemetryFrame {
            expected: TELEMETRY_HEADER_BYTES,
            actual: header_read,
        });
    }

    let header = parse_telemetry_header(header_bytes)?;
    let payload_bytes = header.payload_bytes();
    let mut payload = vec![0_u8; payload_bytes];
    let payload_read = read_up_to(reader, &mut payload)?;
    if payload_read < payload_bytes {
        return Err(ProtocolError::TruncatedTelemetryFrame {
            expected: TELEMETRY_HEADER_BYTES + payload_bytes,
            actual: TELEMETRY_HEADER_BYTES + payload_read,
        });
    }
    decode_telemetry_payload(header, &payload)
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let Some(dst) = buf.get_mut(total..) else {
            break;
        };
        match reader.read(dst) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(ProtocolError::Io(err)),
        }
    }
    Ok(total)
}

/// Parses and validates a 12-byte binary telemetry frame header.
///
/// # Errors
/// Returns [`ProtocolError::InvalidTelemetryMagic`],
/// [`ProtocolError::UnsupportedTelemetryVersion`], or [`ProtocolError::InvalidValue`] if the
/// header fails validation.
pub fn parse_telemetry_header(header: [u8; TELEMETRY_HEADER_BYTES]) -> Result<TelemetryHeader> {
    let magic = u16::from_le_bytes([header[0], header[1]]);
    if magic != TELEMETRY_MAGIC {
        return Err(ProtocolError::InvalidTelemetryMagic {
            found: magic,
            expected: TELEMETRY_MAGIC,
        });
    }
    let version = header[2];
    if version != TELEMETRY_VERSION {
        return Err(ProtocolError::UnsupportedTelemetryVersion {
            found: version,
            expected: TELEMETRY_VERSION,
        });
    }
    let flags = header[3];
    let seq = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let node_count = u16::from_le_bytes([header[8], header[9]]);
    let fft_bins = u16::from_le_bytes([header[10], header[11]]);

    if node_count > MAX_TELEMETRY_NODES {
        return Err(ProtocolError::InvalidValue {
            field: "node_count",
            reason: format!("node count {node_count} exceeds max {MAX_TELEMETRY_NODES}"),
        });
    }
    if fft_bins > MAX_FFT_BINS {
        return Err(ProtocolError::InvalidValue {
            field: "fft_bins",
            reason: format!("fft_bins count {fft_bins} exceeds max {MAX_FFT_BINS}"),
        });
    }
    if (flags & FLAG_HAS_FFT) == 0 && fft_bins > 0 {
        return Err(ProtocolError::InvalidValue {
            field: "flags",
            reason: "fft_bins > 0 without FLAG_HAS_FFT set".to_owned(),
        });
    }
    Ok(TelemetryHeader {
        seq,
        node_count,
        fft_bins,
    })
}

/// Decodes a telemetry frame payload matching a previously validated [`TelemetryHeader`].
///
/// # Errors
/// Returns [`ProtocolError::TruncatedTelemetryFrame`] if `payload` has fewer than
/// `header.payload_bytes()` bytes.
pub fn decode_telemetry_payload(header: TelemetryHeader, payload: &[u8]) -> Result<TelemetryFrame> {
    let expected_payload = header.payload_bytes();
    if payload.len() < expected_payload {
        return Err(ProtocolError::TruncatedTelemetryFrame {
            expected: TELEMETRY_HEADER_BYTES + expected_payload,
            actual: TELEMETRY_HEADER_BYTES + payload.len(),
        });
    }
    let meters_bytes = usize::from(header.node_count) * METER_RECORD_BYTES;
    let mut meters = Vec::with_capacity(usize::from(header.node_count));
    let meters_slice =
        payload
            .get(..meters_bytes)
            .ok_or(ProtocolError::TruncatedTelemetryFrame {
                expected: TELEMETRY_HEADER_BYTES + expected_payload,
                actual: TELEMETRY_HEADER_BYTES + payload.len(),
            })?;

    for chunk in meters_slice.as_chunks::<METER_RECORD_BYTES>().0 {
        meters.push(MeterRecord {
            node_id: NodeId(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
            peak_l_db: f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            peak_r_db: f32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
            rms_l_db: f32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]),
            rms_r_db: f32::from_le_bytes([chunk[16], chunk[17], chunk[18], chunk[19]]),
            gr_db: f32::from_le_bytes([chunk[20], chunk[21], chunk[22], chunk[23]]),
        });
    }

    let fft_slice = payload.get(meters_bytes..expected_payload).ok_or(
        ProtocolError::TruncatedTelemetryFrame {
            expected: TELEMETRY_HEADER_BYTES + expected_payload,
            actual: TELEMETRY_HEADER_BYTES + payload.len(),
        },
    )?;
    let mut bins = Vec::with_capacity(usize::from(header.fft_bins));
    for &chunk in fft_slice.as_chunks::<4>().0 {
        bins.push(f32::from_le_bytes(chunk));
    }

    Ok(TelemetryFrame {
        seq: header.seq,
        meters,
        fft_bins: bins,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn subscribe_header_roundtrip_and_validation() {
        let sub = TelemetrySubscribe {
            fps: 60,
            fft_node_id: Some(NodeId(42)),
        };
        let encoded = sub.encode();
        assert_eq!(TelemetrySubscribe::decode(encoded).unwrap(), sub);

        let meters_only = TelemetrySubscribe {
            fps: 30,
            fft_node_id: None,
        };
        assert_eq!(
            TelemetrySubscribe::decode(meters_only.encode()).unwrap(),
            meters_only
        );

        let mut bad_fps = meters_only.encode();
        bad_fps[3] = 0;
        assert!(TelemetrySubscribe::decode(bad_fps).is_err());
    }

    #[test]
    fn telemetry_frame_roundtrips_with_and_without_fft() {
        let frame = TelemetryFrame {
            seq: 123,
            meters: vec![
                MeterRecord {
                    node_id: NodeId(7),
                    peak_l_db: -3.2,
                    peak_r_db: -4.1,
                    rms_l_db: -14.0,
                    rms_r_db: -15.5,
                    gr_db: -2.0,
                },
                MeterRecord {
                    node_id: NodeId(9),
                    peak_l_db: -60.0,
                    peak_r_db: -60.0,
                    rms_l_db: -60.0,
                    rms_r_db: -60.0,
                    gr_db: 0.0,
                },
            ],
            fft_bins: vec![-80.0, -45.5, -12.25, -30.0],
        };

        let mut wire = Vec::new();
        write_telemetry_frame(&mut wire, &frame).unwrap();
        assert_eq!(
            wire.len(),
            TELEMETRY_HEADER_BYTES + 2 * METER_RECORD_BYTES + 4 * 4
        );

        let decoded_slice = decode_telemetry_frame(&wire).unwrap();
        assert_eq!(decoded_slice, frame);

        let mut cursor = Cursor::new(wire);
        let decoded_stream = read_telemetry_frame(&mut cursor).unwrap();
        assert_eq!(decoded_stream, frame);
        assert!(matches!(
            read_telemetry_frame(&mut cursor),
            Err(ProtocolError::UnexpectedEof)
        ));
    }

    #[test]
    fn rejects_corrupt_magic_version_and_truncated_frames() {
        let frame = TelemetryFrame {
            seq: 1,
            meters: vec![MeterRecord {
                node_id: NodeId(1),
                peak_l_db: 0.0,
                peak_r_db: 0.0,
                rms_l_db: -3.0,
                rms_r_db: -3.0,
                gr_db: 0.0,
            }],
            fft_bins: Vec::new(),
        };
        let mut bytes = Vec::new();
        encode_telemetry_frame(&frame, &mut bytes).unwrap();

        // Truncated
        assert!(matches!(
            decode_telemetry_frame(&bytes[..bytes.len() - 1]),
            Err(ProtocolError::TruncatedTelemetryFrame { .. })
        ));

        // Bad magic
        let mut bad_magic = bytes.clone();
        bad_magic[0] = 0x00;
        assert!(matches!(
            decode_telemetry_frame(&bad_magic),
            Err(ProtocolError::InvalidTelemetryMagic { .. })
        ));

        // Partial header over stream must report TruncatedTelemetryFrame, not clean EOF.
        let mut partial = Cursor::new(&bytes[..5]);
        assert!(matches!(
            read_telemetry_frame(&mut partial),
            Err(ProtocolError::TruncatedTelemetryFrame {
                expected: TELEMETRY_HEADER_BYTES,
                actual: 5
            })
        ));

        // Partial payload over stream must report exact bytes read (header + partial payload).
        let mut partial_payload = Cursor::new(&bytes[..TELEMETRY_HEADER_BYTES + 10]);
        assert!(matches!(
            read_telemetry_frame(&mut partial_payload),
            Err(ProtocolError::TruncatedTelemetryFrame {
                expected,
                actual
            }) if expected == bytes.len() && actual == TELEMETRY_HEADER_BYTES + 10
        ));

        // Bad version
        let mut bad_ver = bytes;
        bad_ver[2] = 99;
        assert!(matches!(
            decode_telemetry_frame(&bad_ver),
            Err(ProtocolError::UnsupportedTelemetryVersion { .. })
        ));
    }
}
