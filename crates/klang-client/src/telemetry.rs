//! Async Unix-domain socket reader for `klangd`'s binary `telemetry.sock`.

use std::path::Path;

use klang_protocol::{
    MAX_FFT_BINS, MAX_TELEMETRY_NODES, METER_RECORD_BYTES, ProtocolError, TELEMETRY_HEADER_BYTES,
    TELEMETRY_MAGIC, TELEMETRY_VERSION, TelemetryFrame, TelemetrySubscribe, decode_telemetry_frame,
    default_telemetry_socket_path,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;

use crate::error::{ClientError, Result};

/// Async client streaming 60 Hz meters and optional FFT frames from `telemetry.sock`.
#[derive(Debug)]
pub struct TelemetryClient {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl TelemetryClient {
    /// Connects to the default `$XDG_RUNTIME_DIR/klang/telemetry.sock` and subscribes.
    ///
    /// # Errors
    /// Returns [`ClientError`] if connecting or sending the subscription header fails.
    pub async fn connect_default(subscribe: TelemetrySubscribe) -> Result<Self> {
        Self::connect(&default_telemetry_socket_path(), subscribe).await
    }

    /// Connects to `socket_path` and sends the 8-byte [`TelemetrySubscribe`] header.
    ///
    /// # Errors
    /// Returns [`ClientError`] if connecting or writing the header fails.
    pub async fn connect(socket_path: &Path, subscribe: TelemetrySubscribe) -> Result<Self> {
        let mut stream = UnixStream::connect(socket_path).await?;
        let header = subscribe.encode();
        stream.write_all(&header).await?;
        stream.flush().await?;
        Ok(Self {
            stream,
            buf: Vec::with_capacity(TELEMETRY_HEADER_BYTES + 16 * METER_RECORD_BYTES),
        })
    }

    /// Reads and decodes the next binary [`TelemetryFrame`] from `klangd`.
    ///
    /// # Errors
    /// Returns [`ClientError::Disconnected`] on clean EOF before a frame,
    /// [`ClientError::Protocol`] on malformed or truncated frames, or [`ClientError::Io`].
    pub async fn next_frame(&mut self) -> Result<TelemetryFrame> {
        let mut header = [0_u8; TELEMETRY_HEADER_BYTES];
        let header_read = read_up_to(&mut self.stream, &mut header).await?;
        if header_read == 0 {
            return Err(ClientError::Disconnected);
        }
        if header_read < TELEMETRY_HEADER_BYTES {
            return Err(ClientError::Protocol(
                ProtocolError::TruncatedTelemetryFrame {
                    expected: TELEMETRY_HEADER_BYTES,
                    actual: header_read,
                },
            ));
        }

        let magic = u16::from_le_bytes([header[0], header[1]]);
        if magic != TELEMETRY_MAGIC {
            return Err(ClientError::Protocol(
                ProtocolError::InvalidTelemetryMagic {
                    found: magic,
                    expected: TELEMETRY_MAGIC,
                },
            ));
        }
        let version = header[2];
        if version != TELEMETRY_VERSION {
            return Err(ClientError::Protocol(
                ProtocolError::UnsupportedTelemetryVersion {
                    found: version,
                    expected: TELEMETRY_VERSION,
                },
            ));
        }

        let node_count = u16::from_le_bytes([header[8], header[9]]);
        let fft_bins = u16::from_le_bytes([header[10], header[11]]);
        if node_count > MAX_TELEMETRY_NODES {
            return Err(ClientError::Protocol(ProtocolError::InvalidValue {
                field: "node_count",
                reason: format!("node count {node_count} exceeds max {MAX_TELEMETRY_NODES}"),
            }));
        }
        if fft_bins > MAX_FFT_BINS {
            return Err(ClientError::Protocol(ProtocolError::InvalidValue {
                field: "fft_bins",
                reason: format!("fft_bins count {fft_bins} exceeds max {MAX_FFT_BINS}"),
            }));
        }

        let payload_bytes =
            usize::from(node_count) * METER_RECORD_BYTES + usize::from(fft_bins) * 4;
        let total_bytes = TELEMETRY_HEADER_BYTES + payload_bytes;
        self.buf.resize(total_bytes, 0);
        if let Some(dst) = self.buf.get_mut(..TELEMETRY_HEADER_BYTES) {
            dst.copy_from_slice(&header);
        }

        let payload_read = if let Some(payload_dst) = self.buf.get_mut(TELEMETRY_HEADER_BYTES..) {
            read_up_to(&mut self.stream, payload_dst).await?
        } else {
            0
        };
        if payload_read < payload_bytes {
            return Err(ClientError::Protocol(
                ProtocolError::TruncatedTelemetryFrame {
                    expected: total_bytes,
                    actual: TELEMETRY_HEADER_BYTES + payload_read,
                },
            ));
        }

        Ok(decode_telemetry_frame(&self.buf)?)
    }
}

async fn read_up_to(stream: &mut UnixStream, buf: &mut [u8]) -> Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let Some(dst) = buf.get_mut(total..) else {
            break;
        };
        let n = stream.read(dst).await?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}
