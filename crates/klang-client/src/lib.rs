//! Typed async Unix-domain socket client SDK for `klangd`.
//!
//! Shared by `klang` CLI, `klang-gui`, `klang-control`, and third-party Rust tools.

mod control;
mod error;
mod rpc;
mod telemetry;

/// Re-exported protocol version supported by this client SDK.
pub const CLIENT_PROTOCOL_VERSION: &str = klang_protocol::PROTOCOL_VERSION;

pub use control::{ClientConfig, KlangClient, ServiceLease};
pub use error::{ClientError, Result};
pub use telemetry::TelemetryClient;

/// Verifies via `SO_PEERCRED` that the connected Unix socket peer belongs to the current user,
/// preventing `/tmp/klang-$USER` fake-daemon hijacking when `XDG_RUNTIME_DIR` is unset.
#[cfg(unix)]
pub(crate) fn verify_peer_uid(stream: &tokio::net::UnixStream) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    let peer = stream.peer_cred()?;
    let self_uid = std::fs::metadata("/proc/self")?.uid();
    if peer.uid() != self_uid {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing connection to socket owned by uid {} (expected uid {})",
                peer.uid(),
                self_uid
            ),
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use klang_protocol::{
        AudioStatus, ClientSource, EventNotification, EventTopic, HelloResult, MeterRecord, NodeId,
        PROTOCOL_VERSION, Revision, RpcError, RpcErrorCode, RpcNotification, RpcRequest,
        RpcResponse, TELEMETRY_SUBSCRIBE_BYTES, TelemetryFrame, TelemetrySubscribe, ToggleAction,
        ToggleTargetParams, decode_line, encode_line, encode_telemetry_frame, methods::method,
    };
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::UnixListener;

    use super::*;

    fn spawn_mock_control_server(listener: UnixListener) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();

            loop {
                line.clear();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 {
                    break;
                }
                let req: RpcRequest = decode_line(&line).unwrap();
                match req.method.as_str() {
                    method::SYSTEM_HELLO => {
                        let res = RpcResponse::ok(
                            req.id,
                            &HelloResult {
                                protocol: PROTOCOL_VERSION.to_owned(),
                                daemon_version: "0.1.0-test".to_owned(),
                                revision: Revision(5),
                                capabilities: vec!["dsp.inline".to_owned()],
                            },
                        )
                        .unwrap();
                        write_half
                            .write_all(encode_line(&res).unwrap().as_bytes())
                            .await
                            .unwrap();
                    }
                    method::SYSTEM_STATUS => {
                        let res = RpcResponse::ok(
                            req.id,
                            &AudioStatus {
                                pipewire_connected: false,
                                sample_rate: 48_000,
                                quantum: 256,
                                latency_ms: 5.333,
                                xruns: 0,
                                dsp_cpu_percent: 1.2,
                                active_profile: Some("default".to_owned()),
                                revision: Revision(5),
                            },
                        )
                        .unwrap();
                        write_half
                            .write_all(encode_line(&res).unwrap().as_bytes())
                            .await
                            .unwrap();
                    }
                    method::MIXER_SET_MUTE => {
                        let res = RpcResponse::ok_null(req.id);
                        write_half
                            .write_all(encode_line(&res).unwrap().as_bytes())
                            .await
                            .unwrap();
                    }
                    method::EVENTS_SUBSCRIBE => {
                        let res = RpcResponse::ok_null(req.id);
                        write_half
                            .write_all(encode_line(&res).unwrap().as_bytes())
                            .await
                            .unwrap();

                        let event = EventNotification {
                            revision: Revision(6),
                            topic: EventTopic::Mixer,
                            source: ClientSource::Cli,
                            payload: serde_json::json!({ "muted": true }),
                        };
                        let notif = RpcNotification::new(method::EVENTS_NOTIFY, &event).unwrap();
                        write_half
                            .write_all(encode_line(&notif).unwrap().as_bytes())
                            .await
                            .unwrap();
                    }
                    _ => {
                        let res = RpcResponse::err(
                            Some(req.id),
                            RpcError::new(RpcErrorCode::METHOD_NOT_FOUND, "unknown method"),
                        );
                        write_half
                            .write_all(encode_line(&res).unwrap().as_bytes())
                            .await
                            .unwrap();
                    }
                }
                write_half.flush().await.unwrap();
            }
        })
    }

    #[tokio::test]
    async fn control_client_handles_hello_rpc_void_errors_and_events() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = spawn_mock_control_server(listener);

        let config = ClientConfig::new("test-cli", ClientSource::Cli)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2));
        let client = KlangClient::connect(config).await.unwrap();
        assert_eq!(client.hello().revision, Revision(5));

        let status = client.status().await.unwrap();
        assert_eq!(status.sample_rate, 48_000);

        client
            .set_mute(&ToggleTargetParams {
                target: "mic".to_owned(),
                action: ToggleAction::Toggle,
            })
            .await
            .unwrap();

        let err = client
            .call_no_params::<serde_json::Value>("does.not.exist")
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ClientError::Rpc(rpc_err) if rpc_err.code == RpcErrorCode::METHOD_NOT_FOUND
        ));

        let mut events = client.events();
        client.subscribe(vec![EventTopic::Mixer]).await.unwrap();
        let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.topic, EventTopic::Mixer);
        assert_eq!(event.revision, Revision(6));

        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn event_receivers_close_when_daemon_disconnects() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let req: RpcRequest = decode_line(&line).unwrap();
            let res = RpcResponse::ok(
                req.id,
                &HelloResult {
                    protocol: PROTOCOL_VERSION.to_owned(),
                    daemon_version: "0.1.0-test".to_owned(),
                    revision: Revision(1),
                    capabilities: Vec::new(),
                },
            )
            .unwrap();
            write_half
                .write_all(encode_line(&res).unwrap().as_bytes())
                .await
                .unwrap();
            write_half.flush().await.unwrap();
            // Drop the socket immediately to simulate daemon disconnect.
        });

        let config = ClientConfig::new("test-cli", ClientSource::Cli)
            .with_socket_path(&sock)
            .with_timeout(Duration::from_secs(2));
        let client = KlangClient::connect(config).await.unwrap();
        let mut events = client.events();

        server.await.unwrap();

        let err = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("events.recv() should not hang after daemon disconnects")
            .unwrap_err();
        assert_eq!(err, tokio::sync::broadcast::error::RecvError::Closed);

        // Subsequent subscribers after disconnect also observe a closed channel immediately.
        let mut late_events = client.events();
        assert_eq!(
            late_events.recv().await.unwrap_err(),
            tokio::sync::broadcast::error::RecvError::Closed
        );
    }

    #[tokio::test]
    async fn telemetry_client_subscribes_and_streams_frames() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("telemetry.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let expected_frame = TelemetryFrame {
            seq: 9,
            meters: vec![MeterRecord {
                node_id: NodeId(12),
                peak_l_db: -6.0,
                peak_r_db: -6.5,
                rms_l_db: -18.0,
                rms_r_db: -18.5,
                gr_db: -1.5,
            }],
            fft_bins: vec![-70.0, -35.0, -10.0],
        };
        let frame_for_server = expected_frame.clone();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut sub_bytes = [0_u8; TELEMETRY_SUBSCRIBE_BYTES];
            stream.read_exact(&mut sub_bytes).await.unwrap();
            let sub = TelemetrySubscribe::decode(sub_bytes).unwrap();
            assert_eq!(sub.fps, 60);
            assert_eq!(sub.fft_node_id, Some(NodeId(12)));

            let mut wire = Vec::new();
            encode_telemetry_frame(&frame_for_server, &mut wire).unwrap();
            stream.write_all(&wire).await.unwrap();
            stream.flush().await.unwrap();
        });

        let mut client = TelemetryClient::connect(
            &sock,
            TelemetrySubscribe {
                fps: 60,
                fft_node_id: Some(NodeId(12)),
            },
        )
        .await
        .unwrap();

        let received = client.next_frame().await.unwrap();
        assert_eq!(received, expected_frame);

        let eof = client.next_frame().await.unwrap_err();
        assert!(matches!(eof, ClientError::Disconnected));

        server.await.unwrap();
    }
}
