//! Typed async Unix-domain socket client SDK for `klangd`.
//!
//! Shared by `klang` CLI, `klang-gui`, `klang-control`, and third-party Rust tools.

mod control;
mod error;
mod rpc;
mod telemetry;
#[cfg(test)]
mod tests;

/// Re-exported protocol version supported by this client SDK.
pub const CLIENT_PROTOCOL_VERSION: &str = klang_protocol::PROTOCOL_VERSION;

pub use control::{ClientConfig, KlangClient, ServiceLease};
pub use error::{ClientError, Result};
pub use telemetry::TelemetryClient;

/// Verifies via `SO_PEERCRED` that the connected Unix socket peer belongs to the current user,
/// preventing `/tmp/klang-$USER-$UID` fake-daemon hijacking when `XDG_RUNTIME_DIR` is unset.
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
