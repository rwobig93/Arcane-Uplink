//! The Linux executor: the agent runs unprivileged, so every action goes to
//! the root action helper (`uplink-agent act-helper`) through
//! `arcane-uplink-act.socket`, which only the agent account can open. The
//! helper re-checks the safety policy and polkit for the same app process
//! before it acts; see `crate::act_helper`.
//!
//! Without the socket (an AppImage, or the socket unit stopped) every action
//! reports `Unavailable` with a reinstall hint.

pub mod client;

use std::io;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};
use uplink_proto::actions::{
    ActionCapabilities, ActionErrorCode, ActionFailure, Availability, JobId, JobResult,
};

use super::executor::{Account, CancelToken, EntityExecutor, ExecRequest, ProgressSink};
use crate::act_helper::ops::helper_capabilities;
use crate::act_helper::protocol::{HelperRequest, Subject, PROTOCOL_VERSION};

/// Why nothing can run without the helper.
pub const HELPER_MISSING: &str = "The Arcane Uplink action helper is not installed or not running. Reinstall Arcane Uplink from the deb or rpm package to use this.";
const NO_SUBJECT: &str =
    "Arcane Uplink could not identify the app that asked for this. Restart the app and try again.";

/// A connected stream to the helper.
pub trait HelperStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> HelperStream for T {}

/// Reaches the helper.
#[async_trait]
pub trait HelperConnector: Send + Sync + 'static {
    /// Whether the helper's socket exists.
    fn installed(&self) -> bool;
    async fn connect(&self) -> io::Result<Box<dyn HelperStream>>;
}

/// The systemd socket at [`crate::act_helper::protocol::SOCKET_PATH`],
/// accepted only when root serves it.
#[cfg(unix)]
#[derive(Debug, Clone, Default)]
pub struct SocketConnector;

#[cfg(unix)]
#[async_trait]
impl HelperConnector for SocketConnector {
    fn installed(&self) -> bool {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata(crate::act_helper::protocol::SOCKET_PATH)
            .is_ok_and(|meta| meta.file_type().is_socket())
    }

    async fn connect(&self) -> io::Result<Box<dyn HelperStream>> {
        let stream =
            tokio::net::UnixStream::connect(crate::act_helper::protocol::SOCKET_PATH).await?;
        // /run is root's; still refuse anything but a root listener.
        let server = stream.peer_cred()?;
        if server.uid() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the action helper socket is served by uid {}", server.uid()),
            ));
        }
        Ok(Box::new(stream))
    }
}

/// Forwards every action to the root helper.
pub struct LinuxEntityExecutor<C = DefaultConnector> {
    connector: C,
    cancel_grace: Duration,
}

#[cfg(unix)]
pub type DefaultConnector = SocketConnector;
#[cfg(not(unix))]
pub type DefaultConnector = NoHelper;

/// No helper exists on this OS.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHelper;

#[async_trait]
impl HelperConnector for NoHelper {
    fn installed(&self) -> bool {
        false
    }

    async fn connect(&self) -> io::Result<Box<dyn HelperStream>> {
        Err(io::ErrorKind::NotFound.into())
    }
}

impl LinuxEntityExecutor {
    pub fn system() -> Self {
        Self::with_connector(DefaultConnector::default())
    }
}

impl<C: HelperConnector> LinuxEntityExecutor<C> {
    pub fn with_connector(connector: C) -> Self {
        Self {
            connector,
            cancel_grace: client::CANCEL_GRACE,
        }
    }

    pub fn with_cancel_grace(mut self, grace: Duration) -> Self {
        self.cancel_grace = grace;
        self
    }

    fn missing() -> ActionFailure {
        ActionFailure::new(ActionErrorCode::Unsupported, HELPER_MISSING)
    }
}

#[async_trait]
impl<C: HelperConnector> EntityExecutor for LinuxEntityExecutor<C> {
    fn capabilities(&self) -> ActionCapabilities {
        if self.connector.installed() {
            helper_capabilities()
        } else {
            ActionCapabilities::all(Availability::unavailable(HELPER_MISSING))
        }
    }

    async fn run(
        &self,
        request: ExecRequest,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        let ExecRequest {
            command, caller, ..
        } = request;
        let (Account::Uid(uid), Some(pid), Some(start_time)) =
            (&caller.account, caller.pid, caller.start_time)
        else {
            return Err(ActionFailure::new(
                ActionErrorCode::AccessDenied,
                NO_SUBJECT,
            ));
        };
        if !self.connector.installed() {
            return Err(Self::missing());
        }
        let stream = self.connector.connect().await.map_err(|err| {
            tracing::warn!(%err, "the action helper socket refused the connection");
            Self::missing()
        })?;
        let request = HelperRequest {
            version: PROTOCOL_VERSION,
            job_id: JobId::generate(),
            subject: Subject {
                pid,
                start_time,
                uid: *uid,
            },
            command,
        };
        tracing::info!(helper_job = %request.job_id, kind = ?request.command.kind(), subject_pid = pid, "entity action sent to the action helper");
        client::exchange(stream, &request, &progress, &cancel, self.cancel_grace).await
    }
}

#[cfg(test)]
mod tests;
