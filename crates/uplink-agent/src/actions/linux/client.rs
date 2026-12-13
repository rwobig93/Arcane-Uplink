//! One request to the root action helper over a connected stream: send the
//! request, relay progress, return the final reply; on cancel, send `Cancel`
//! and give the helper a few seconds to stop before dropping the connection.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use uplink_proto::actions::{ActionErrorCode, ActionFailure, JobResult};

use crate::act_helper::protocol::{
    write_line, AgentControl, HelperReply, HelperRequest, LineReader, ProtocolError,
    MAX_REPLY_BYTES,
};
use crate::actions::{CancelToken, ProgressSink};

/// How long a cancelled request waits for the helper's final reply.
pub const CANCEL_GRACE: Duration = Duration::from_secs(5);

const HELPER_FAILED: &str = "The Arcane Uplink action helper stopped unexpectedly. Check journalctl -u 'arcane-uplink-act@*'.";
const STOPPED: &str = "The action was stopped.";

fn lost(err: impl std::fmt::Display) -> ActionFailure {
    tracing::warn!(%err, "the action helper connection failed");
    ActionFailure::new(ActionErrorCode::Internal, HELPER_FAILED)
}

/// Runs `request` over `stream` to completion or cancellation.
pub async fn exchange<S>(
    stream: S,
    request: &HelperRequest,
    progress: &ProgressSink,
    cancel: &CancelToken,
    grace: Duration,
) -> Result<JobResult, ActionFailure>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = LineReader::new(BufReader::new(reader));
    write_line(&mut writer, request).await.map_err(lost)?;

    let mut cancelled = false;
    loop {
        let next = lines.read_json::<HelperReply>(MAX_REPLY_BYTES);
        let reply = if cancelled {
            match tokio::time::timeout(grace, next).await {
                Ok(reply) => reply,
                Err(_) => return Err(ActionFailure::new(ActionErrorCode::Internal, STOPPED)),
            }
        } else {
            tokio::select! {
                reply = next => reply,
                _ = cancel.cancelled() => {
                    cancelled = true;
                    if write_line(&mut writer, &AgentControl::Cancel).await.is_err() {
                        return Err(ActionFailure::new(ActionErrorCode::Internal, STOPPED));
                    }
                    continue;
                }
            }
        };
        match reply {
            Ok(HelperReply::Progress(update)) => progress.report(update),
            Ok(HelperReply::Done(result)) => return result,
            Err(ProtocolError::Closed) if cancelled => {
                return Err(ActionFailure::new(ActionErrorCode::Internal, STOPPED))
            }
            Err(err) => return Err(lost(err)),
        }
    }
}
