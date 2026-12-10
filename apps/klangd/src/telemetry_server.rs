//! Binary `telemetry.sock` Unix-domain socket server streaming 30/60 Hz Peak/RMS/GR meters
//! and on-demand off-RT FFT spectrum bins from [`TelemetryHub`].

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use klang_engine::TelemetryHub;
use klang_protocol::{
    NodeId, TELEMETRY_SUBSCRIBE_BYTES, TelemetrySubscribe, encode_telemetry_frame,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, watch};
use tokio::time::{MissedTickBehavior, timeout};
use tracing::{debug, info, warn};

use crate::server::{ensure_socket_path_available, prepare_socket_dir};

const SUBSCRIBE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_FRAME_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SUBSCRIBER_FPS: u8 = 120;
const MAX_TELEMETRY_SUBSCRIBERS: usize = 32;

/// RAII guard ensuring `TelemetryHub::release_fft` runs whenever a subscriber disconnects.
struct FftGuard {
    hub: Arc<TelemetryHub>,
    node_id: NodeId,
}

impl Drop for FftGuard {
    fn drop(&mut self) {
        self.hub.release_fft(self.node_id);
    }
}

/// RAII guard unlinking `telemetry.sock` on normal shutdown or setup failure.
struct SocketUnlinkGuard {
    path: PathBuf,
}

impl Drop for SocketUnlinkGuard {
    fn drop(&mut self) {
        if self.path.exists() {
            drop(fs::remove_file(&self.path));
        }
    }
}

/// Binds `telemetry.sock` and streams binary telemetry frames to subscribers until `shutdown_rx`
/// becomes `true`.
pub(crate) async fn serve_telemetry_socket(
    socket_path: &Path,
    hub: Arc<TelemetryHub>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    prepare_socket_dir(socket_path)?;
    ensure_socket_path_available(socket_path).await?;

    let daemon_uid = fs::metadata("/proc/self")
        .context("reading /proc/self to determine daemon UID")?
        .uid();

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding telemetry socket at {}", socket_path.display()))?;
    let _unlink_guard = SocketUnlinkGuard {
        path: socket_path.to_path_buf(),
    };
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("setting 0600 permissions on {}", socket_path.display()))?;
    info!(path = %socket_path.display(), "klangd telemetry socket listening");

    let permits = Arc::new(Semaphore::new(MAX_TELEMETRY_SUBSCRIBERS));

    loop {
        if *shutdown_rx.borrow() {
            info!("klangd telemetry socket shutting down");
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    info!("klangd telemetry socket shutting down");
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                            warn!(
                                max = MAX_TELEMETRY_SUBSCRIBERS,
                                "rejecting telemetry subscriber: connection cap reached"
                            );
                            continue;
                        };
                        let hub_clone = Arc::clone(&hub);
                        let sub_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_subscriber(stream, hub_clone, daemon_uid, sub_shutdown).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to accept telemetry subscriber");
                    }
                }
            }
        }
    }

    Ok(())
}

async fn handle_subscriber(
    mut stream: UnixStream,
    hub: Arc<TelemetryHub>,
    daemon_uid: u32,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    if !stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == daemon_uid)
    {
        warn!("rejecting telemetry client with mismatched peer UID");
        return;
    }

    let mut raw_sub = [0_u8; TELEMETRY_SUBSCRIBE_BYTES];
    match timeout(SUBSCRIBE_HANDSHAKE_TIMEOUT, stream.read_exact(&mut raw_sub)).await {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => {
            debug!(error = %err, "telemetry client disconnected before subscribe header");
            return;
        }
        Err(_) => {
            debug!("telemetry subscribe handshake timed out");
            return;
        }
    }

    let sub = match TelemetrySubscribe::decode(raw_sub) {
        Ok(sub) => sub,
        Err(err) => {
            debug!(error = %err, "invalid telemetry subscribe header");
            return;
        }
    };

    let fps = sub.fps.clamp(1, MAX_SUBSCRIBER_FPS);
    let _fft_guard = sub.fft_node_id.map(|node_id| {
        hub.acquire_fft(node_id);
        FftGuard {
            hub: Arc::clone(&hub),
            node_id,
        }
    });

    let period = Duration::from_secs_f64(1.0 / f64::from(fps));
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let mut seq = 0_u32;
    let mut wire_buf = Vec::with_capacity(1024);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                seq = seq.wrapping_add(1);
                let frame = if sub.fft_node_id.is_some() {
                    let hub_bg = Arc::clone(&hub);
                    let target = sub.fft_node_id;
                    let Ok(frame) = tokio::task::spawn_blocking(move || {
                        hub_bg.sample_frame(seq, target)
                    })
                    .await
                    else {
                        break;
                    };
                    frame
                } else {
                    hub.sample_frame(seq, None)
                };
                wire_buf.clear();
                if let Err(err) = encode_telemetry_frame(&frame, &mut wire_buf) {
                    warn!(error = %err, "failed to encode telemetry frame");
                    break;
                }
                match timeout(WRITE_FRAME_TIMEOUT, stream.write_all(&wire_buf)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) | Err(_) => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use klang_client::TelemetryClient;
    use klang_config::ConfigStore;
    use klang_engine::KlangEngine;
    use klang_protocol::{
        ClientSource, CreateVirtualParams, Decibels, DspEffectParams, RpcRequest, VirtualNodeKind,
        methods::method,
    };
    use klang_pw::MockPipeWire;

    use super::*;

    #[tokio::test]
    async fn telemetry_socket_streams_live_meters_and_on_demand_fft() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("telemetry.sock");

        let mut engine = KlangEngine::new(
            Box::new(MockPipeWire::seeded_desktop()),
            ConfigStore::new(dir.path().join("cfg")),
        );

        let create_req = RpcRequest::new(
            1_u32,
            method::VIRTUAL_CREATE,
            &CreateVirtualParams {
                id: "music".to_owned(),
                label: "Music".to_owned(),
                kind: VirtualNodeKind::Sink,
                channels: 2,
                color: None,
                dsp: Vec::new(),
            },
        )
        .unwrap();
        let outcome = engine.handle_request(ClientSource::Cli, &create_req);
        let klang_protocol::RpcOutcome::Result(created) = outcome.response.outcome else {
            panic!("expected virtual.create result");
        };
        let raw_node_id = created["node_id"].as_u64().unwrap();
        let node_id = NodeId(u32::try_from(raw_node_id).unwrap());

        let add_fx = RpcRequest::new(
            2_u32,
            method::DSP_ADD_EFFECT,
            &klang_protocol::AddEffectParams {
                target: "music".to_owned(),
                effect: DspEffectParams::Limiter {
                    ceiling_db: Decibels::new(-3.0).unwrap(),
                    release_ms: 30.0,
                },
                index: None,
            },
        )
        .unwrap();
        assert!(matches!(
            engine
                .handle_request(ClientSource::Cli, &add_fx)
                .response
                .outcome,
            klang_protocol::RpcOutcome::Result(_)
        ));

        let hub = engine.telemetry_hub();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let sock_clone = sock.clone();
        let server_task = tokio::spawn(async move {
            serve_telemetry_socket(&sock_clone, hub, shutdown_rx)
                .await
                .unwrap();
        });

        for _ in 0..500 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(sock.exists(), "telemetry socket never appeared");

        let mut client = TelemetryClient::connect(
            &sock,
            TelemetrySubscribe {
                fps: 60,
                fft_node_id: Some(node_id),
            },
        )
        .await
        .unwrap();

        // The server enables the FFT tap only once it has handled the subscription, which may
        // be after audio was pumped: keep feeding audio until an active frame arrives.
        let mut got_active = false;
        for _ in 0..50 {
            pump_sine_blocks(&mut engine, node_id, 1_000.0, 12);
            let frame = timeout(Duration::from_secs(1), client.next_frame())
                .await
                .unwrap()
                .unwrap();
            if let Some(m) = frame.meters.iter().find(|m| m.node_id == node_id)
                && m.peak_l_db > -10.0
                && !frame.fft_bins.is_empty()
            {
                assert!(m.gr_db < -1.0, "expected limiter GR, got {}", m.gr_db);
                got_active = true;
                break;
            }
        }
        assert!(got_active, "expected active meter and FFT frame");

        drop(client);
        shutdown_tx.send(true).unwrap();
        server_task.await.unwrap();
        assert!(!sock.exists(), "telemetry.sock should be unlinked on exit");
    }

    fn pump_sine_blocks(engine: &mut KlangEngine, node_id: NodeId, freq_hz: f32, blocks: usize) {
        let mut l = [0.0_f32; 256];
        let mut r = [0.0_f32; 256];
        let mut phase = 0_usize;
        for _ in 0..blocks {
            for i in 0..256 {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "test phase counter is small"
                )]
                let s = (2.0 * PI * freq_hz * (phase as f32) / 48_000.0).sin();
                l[i] = s;
                r[i] = s;
                phase += 1;
            }
            engine.pump_mock_audio(node_id, &mut l, &mut r).unwrap();
        }
    }
}
