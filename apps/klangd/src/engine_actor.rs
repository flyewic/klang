//! Dedicated OS thread actor owning [`KlangEngine`] so blocking PipeWire calls never stall
//! `klangd`'s Tokio socket/signal runtime.

use std::thread::{self, JoinHandle};

use anyhow::{Context as _, Result};
use klang_config::ResumeState;
use klang_engine::{DispatchOutcome, KlangEngine};
use klang_protocol::{
    ClientSource, EventNotification, RpcError, RpcErrorCode, RpcRequest, RpcResponse,
};
use tokio::sync::{mpsc, oneshot};

const ENGINE_QUEUE_CAPACITY: usize = 128;

enum EngineMsg {
    HandleRequest {
        source: ClientSource,
        req: RpcRequest,
        reply: oneshot::Sender<DispatchOutcome>,
    },
    ReconcileStreams {
        reply: oneshot::Sender<Result<(usize, Vec<EventNotification>), RpcError>>,
    },
    ExportResume {
        reply: oneshot::Sender<Result<ResumeState, RpcError>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Async handle communicating with the dedicated `klang-engine` OS thread over a bounded channel.
#[derive(Debug, Clone)]
pub(crate) struct EngineHandle {
    tx: mpsc::Sender<EngineMsg>,
}

impl EngineHandle {
    /// Spawns a dedicated `"klang-engine"` OS thread that owns `engine` exclusively.
    ///
    /// Returns the cloneable handle and the thread [`JoinHandle`] so the caller can wait for
    /// PipeWire teardown to complete cleanly on exit. If all handles are dropped without an
    /// explicit [`Self::shutdown`] call (e.g. startup failure), the actor still calls
    /// [`KlangEngine::shutdown`] before exiting.
    pub(crate) fn spawn(mut engine: KlangEngine) -> Result<(Self, JoinHandle<()>)> {
        let (tx, mut rx) = mpsc::channel::<EngineMsg>(ENGINE_QUEUE_CAPACITY);
        let join = thread::Builder::new()
            .name("klang-engine".to_owned())
            .spawn(move || {
                let mut shut_down = false;
                while let Some(msg) = rx.blocking_recv() {
                    match msg {
                        EngineMsg::HandleRequest { source, req, reply } => {
                            let outcome = engine.handle_request(source, &req);
                            drop(reply.send(outcome));
                        }
                        EngineMsg::ReconcileStreams { reply } => {
                            let res = engine.reconcile_streams_with_events();
                            drop(reply.send(res));
                        }
                        EngineMsg::ExportResume { reply } => {
                            drop(reply.send(engine.export_resume_state()));
                        }
                        EngineMsg::Shutdown { reply } => {
                            engine.shutdown();
                            shut_down = true;
                            if reply.send(()).is_err() {
                                // Caller stopped waiting.
                            }
                            break;
                        }
                    }
                }
                if !shut_down {
                    engine.shutdown();
                }
            })
            .context("spawning klang-engine thread")?;
        Ok((Self { tx }, join))
    }

    pub(crate) async fn handle_request(
        &self,
        source: ClientSource,
        req: RpcRequest,
    ) -> DispatchOutcome {
        let req_id = req.id.clone();
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(EngineMsg::HandleRequest {
                source,
                req,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return DispatchOutcome {
                response: RpcResponse::err(
                    Some(req_id),
                    RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine thread disconnected"),
                ),
                events: Vec::new(),
            };
        }
        reply_rx.await.unwrap_or_else(|_| DispatchOutcome {
            response: RpcResponse::err(
                Some(req_id),
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine thread dropped reply"),
            ),
            events: Vec::new(),
        })
    }

    pub(crate) async fn reconcile_streams(
        &self,
    ) -> Result<(usize, Vec<EventNotification>), RpcError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(EngineMsg::ReconcileStreams { reply: reply_tx })
            .await
            .map_err(|_send_err| {
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine thread disconnected")
            })?;
        reply_rx.await.map_err(|_recv_err| {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine thread dropped reply")
        })?
    }

    /// Captures live state for a `system.restart` hand-over.
    pub(crate) async fn export_resume_state(&self) -> Result<ResumeState, RpcError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(EngineMsg::ExportResume { reply: reply_tx })
            .await
            .map_err(|_send_err| {
                RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine thread disconnected")
            })?;
        reply_rx.await.map_err(|_recv_err| {
            RpcError::new(RpcErrorCode::INTERNAL_ERROR, "engine thread dropped reply")
        })?
    }

    pub(crate) async fn shutdown(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(EngineMsg::Shutdown { reply: reply_tx })
            .await
            .is_ok()
        {
            drop(reply_rx.await);
        }
    }
}
