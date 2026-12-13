//! One connection of the root helper, from the peer check to the final
//! reply. Generic over the stream halves so every rule is tested without a
//! socket, root or polkit.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uplink_proto::actions::{ActionErrorCode, ActionFailure, JobKind, JobResult};

use super::auth::{PeerCred, PeerGate, SubjectAuthority};
use super::protocol::{
    write_line, AgentControl, HelperReply, HelperRequest, LineReader, ProtocolError,
    MAX_CONTROL_BYTES, PROGRESS_INTERVAL,
};
use crate::actions::{
    Account, ActionPolicy, CallerIdentity, EntityExecutor, ExecRequest, ProgressSink, TargetGuard,
};

/// How long the helper waits for the request line.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

const NOT_UNDERSTOOD: &str =
    "The action helper did not understand the request. Update Arcane Uplink and try again.";
const STOPPED: &str = "The action was stopped.";
const FAILED: &str = "The action helper could not finish this. Check the system journal.";

/// How a connection ended, for the journal line and the exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// The peer is not the agent account; nothing was read.
    PeerRefused,
    /// No valid request arrived.
    BadRequest(String),
    /// A request was answered (successfully or not).
    Answered {
        kind: JobKind,
        outcome: &'static str,
    },
}

/// Everything one connection needs. The operations are an
/// [`EntityExecutor`], the same seam the agent uses.
#[derive(Clone)]
pub struct HelperSession {
    pub gate: PeerGate,
    pub policy: ActionPolicy,
    pub authority: SubjectAuthority,
    pub operations: Arc<dyn EntityExecutor>,
    pub progress_interval: Duration,
    pub request_timeout: Duration,
}

impl HelperSession {
    pub fn new(
        gate: PeerGate,
        policy: ActionPolicy,
        authority: SubjectAuthority,
        operations: Arc<dyn EntityExecutor>,
    ) -> Self {
        Self {
            gate,
            policy,
            authority,
            operations,
            progress_interval: PROGRESS_INTERVAL,
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    /// Serves one connection. The peer is checked before anything is read.
    pub async fn serve<R, W>(&self, peer: PeerCred, reader: R, mut writer: W) -> SessionEnd
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send,
    {
        if !self.gate.admits(&peer) {
            tracing::warn!(
                caller_uid = peer.uid,
                caller_pid = ?peer.pid,
                "action helper refused a connection that is not the agent account"
            );
            return SessionEnd::PeerRefused;
        }
        let mut lines = LineReader::new(BufReader::new(reader));
        let request = match tokio::time::timeout(self.request_timeout, lines.read_request()).await {
            Ok(Ok(request)) => request,
            Ok(Err(err)) => return self.refuse_request(&mut writer, err.to_string()).await,
            Err(_) => return self.refuse_request(&mut writer, "timed out".into()).await,
        };
        let kind = request.command.kind();
        let job = request.job_id.clone();
        let subject_uid = request.subject.uid;

        let cancel = CancellationToken::new();
        let violation = Arc::new(AtomicBool::new(false));
        let control = tokio::spawn(watch_control(lines, cancel.clone(), violation.clone()));
        let result = self.answer(request, &mut writer, cancel.clone()).await;
        control.abort();

        let outcome = match &result {
            _ if violation.load(Ordering::SeqCst) => "protocol_violation",
            _ if cancel.is_cancelled() => "cancelled",
            Ok(_) => "succeeded",
            Err(failure) => error_label(failure.code),
        };
        tracing::info!(
            job = %job,
            caller_uid = peer.uid,
            subject_uid,
            kind = ?kind,
            outcome,
            "action helper request"
        );
        if let Err(err) = write_line(&mut writer, &HelperReply::Done(result)).await {
            tracing::debug!(%err, "the agent closed the connection before the reply");
        }
        SessionEnd::Answered { kind, outcome }
    }

    async fn refuse_request<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        reason: String,
    ) -> SessionEnd {
        tracing::warn!(%reason, "action helper refused a request");
        let failure = ActionFailure::new(ActionErrorCode::Internal, NOT_UNDERSTOOD);
        let _ = write_line(writer, &HelperReply::Done(Err(failure))).await;
        SessionEnd::BadRequest(reason)
    }

    /// Validation, the policy, the subject and polkit, then the operation.
    async fn answer<W: AsyncWrite + Unpin + Send>(
        &self,
        request: HelperRequest,
        writer: &mut W,
        cancel: CancellationToken,
    ) -> Result<JobResult, ActionFailure> {
        let HelperRequest {
            subject, command, ..
        } = request;
        let policy = self.policy.for_account(&Account::Uid(subject.uid));
        policy.check_request(&command)?;
        self.authority.verify(&subject)?;
        self.authority.authorise(&subject, command.class()).await?;
        // polkit may have waited for the user; the subject must still be the
        // process that asked.
        self.authority.verify(&subject)?;
        if cancel.is_cancelled() {
            return Err(ActionFailure::new(ActionErrorCode::Internal, STOPPED));
        }

        let caller = CallerIdentity {
            account: Account::Uid(subject.uid),
            pid: Some(subject.pid),
            start_time: Some(subject.start_time),
            elevated: subject.uid == 0,
            system: subject.uid == 0,
        };
        let guard = TargetGuard::new(policy, command.acknowledged_warning());
        let (progress_tx, mut progress_rx) = watch::channel(None);
        let sink = ProgressSink::new(move |progress| {
            let _ = progress_tx.send(Some(progress));
        });
        let operations = Arc::clone(&self.operations);
        let job_cancel = cancel.clone();
        let mut operation = tokio::spawn(async move {
            operations
                .run(
                    ExecRequest {
                        command,
                        caller,
                        guard,
                    },
                    sink,
                    job_cancel,
                )
                .await
        });
        let mut next_progress = Instant::now();
        loop {
            tokio::select! {
                biased;
                finished = &mut operation => {
                    return finished.unwrap_or_else(|err| {
                        tracing::error!(%err, "action helper operation failed");
                        Err(ActionFailure::new(ActionErrorCode::Internal, FAILED))
                    });
                }
                changed = progress_rx.changed() => {
                    if changed.is_err() {
                        // The operation dropped its sink; only the result is left.
                        return (&mut operation).await.unwrap_or_else(|_| {
                            Err(ActionFailure::new(ActionErrorCode::Internal, FAILED))
                        });
                    }
                    tokio::time::sleep_until(next_progress).await;
                    let latest = progress_rx.borrow_and_update().clone();
                    if let Some(progress) = latest {
                        if write_line(writer, &HelperReply::Progress(progress)).await.is_err() {
                            cancel.cancel();
                        }
                    }
                    next_progress = Instant::now() + self.progress_interval;
                }
            }
        }
    }
}

/// Reads control lines after the request: `Cancel` and EOF cancel the job;
/// anything else (a second request included) is a protocol violation that
/// cancels it too.
async fn watch_control<R: tokio::io::AsyncBufRead + Unpin>(
    mut lines: LineReader<R>,
    cancel: CancellationToken,
    violation: Arc<AtomicBool>,
) {
    loop {
        match lines.read_json::<AgentControl>(MAX_CONTROL_BYTES).await {
            Ok(AgentControl::Cancel) => {
                cancel.cancel();
            }
            Err(ProtocolError::Closed) | Err(ProtocolError::Io(_)) => {
                cancel.cancel();
                return;
            }
            Err(err) => {
                tracing::warn!(%err, "action helper got an unexpected line after the request");
                violation.store(true, Ordering::SeqCst);
                cancel.cancel();
                return;
            }
        }
    }
}

fn error_label(code: ActionErrorCode) -> &'static str {
    match code {
        ActionErrorCode::Protected => "protected",
        ActionErrorCode::NeedsAcknowledgement => "needs_acknowledgement",
        ActionErrorCode::NotFound => "not_found",
        ActionErrorCode::TargetChanged => "target_changed",
        ActionErrorCode::AccessDenied => "access_denied",
        ActionErrorCode::InUse => "in_use",
        ActionErrorCode::DependentsRunning => "dependents_running",
        ActionErrorCode::CannotStop => "cannot_stop",
        ActionErrorCode::Disabled => "disabled",
        ActionErrorCode::Timeout => "timeout",
        ActionErrorCode::TooMany => "too_many",
        ActionErrorCode::Busy => "busy",
        ActionErrorCode::Unsupported => "unsupported",
        ActionErrorCode::Internal => "internal",
    }
}
