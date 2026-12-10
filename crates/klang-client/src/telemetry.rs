//! Async Unix-domain socket reader for `klangd`'s binary `telemetry.sock`.

use std::path::Path;

use klang_protocol::{
    METER_RECORD_BYTES, ProtocolError, TELEMETRY_HEADER_BYTES, TelemetryFrame, TelemetrySubscribe,
    decode_telemetry_payload, default_telemetry_socket_path, parse_telemetry_header,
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
        crate::verify_peer_uid(&stream)?;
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
        let mut header_bytes = [0_u8; TELEMETRY_HEADER_BYTES];
        let header_read = read_up_to(&mut self.stream, &mut header_bytes).await?;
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

        let header = parse_telemetry_header(header_bytes)?;
        let payload_bytes = header.payload_bytes();
        self.buf.resize(payload_bytes, 0);

        let payload_read = read_up_to(&mut self.stream, &mut self.buf).await?;
        if payload_read < payload_bytes {
            return Err(ClientError::Protocol(
                ProtocolError::TruncatedTelemetryFrame {
                    expected: TELEMETRY_HEADER_BYTES + payload_bytes,
                    actual: TELEMETRY_HEADER_BYTES + payload_read,
                },
            ));
        }

        Ok(decode_telemetry_payload(header, &self.buf)?)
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use klang_protocol::{TELEMETRY_MAGIC, TELEMETRY_SUBSCRIBE_BYTES, TELEMETRY_VERSION};
    use tokio::net::UnixListener;
    use tokio::sync::oneshot;

    use super::*;

    #[tokio::test]
    async fn rejects_fft_bins_without_flag_before_reading_payload() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("telemetry.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (done_tx, done_rx) = oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut sub = [0_u8; TELEMETRY_SUBSCRIBE_BYTES];
            stream.read_exact(&mut sub).await.unwrap();

            // Send header with fft_bins = 4 but flags = 0 (no FLAG_HAS_FFT),
            // and keep the stream open without sending any payload bytes.
            let mut header = [0_u8; TELEMETRY_HEADER_BYTES];
            header[0..2].copy_from_slice(&TELEMETRY_MAGIC.to_le_bytes());
            header[2] = TELEMETRY_VERSION;
            header[3] = 0; // FLAG_HAS_FFT intentionally unset
            header[4..8].copy_from_slice(&1_u32.to_le_bytes());
            header[8..10].copy_from_slice(&0_u16.to_le_bytes());
            header[10..12].copy_from_slice(&4_u16.to_le_bytes());
            stream.write_all(&header).await.unwrap();
            stream.flush().await.unwrap();

            done_rx.await.unwrap();
        });

        let mut client = TelemetryClient::connect(
            &sock,
            TelemetrySubscribe {
                fps: 60,
                fft_node_id: None,
            },
        )
        .await
        .unwrap();

        let err = tokio::time::timeout(Duration::from_secs(1), client.next_frame())
            .await
            .expect("next_frame should fail immediately without waiting for absent FFT bytes")
            .unwrap_err();
        assert!(matches!(
            err,
            ClientError::Protocol(ProtocolError::InvalidValue { field: "flags", .. })
        ));

        done_tx.send(()).unwrap();
        server.await.unwrap();
    }
}
