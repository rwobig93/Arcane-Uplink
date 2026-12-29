//! The helper session end to end over in-memory streams, with an injected
//! peer, polkit, subject probe and operations.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWriteExt, BufReader, ReadBuf};
use tokio::sync::Notify;
use uplink_core::entity_policy::{OsFlavor, PathEnv};
use uplink_proto::actions::{
    ActCommand, ActionCapabilities, ActionErrorCode, ActionFailure, Availability, DeletePaths,
    JobId, JobProgress, JobResult, KillMode, KillProcess, ProcessStart, ProcessTarget,
};
use uplink_proto::transport::UnixPeer;

use super::auth::{ObservedSubject, PeerCred, PeerGate, SubjectAuthority, SubjectProbe};
use super::protocol::{
    write_line, AgentControl, HelperReply, HelperRequest, LineReader, Subject, MAX_REPLY_BYTES,
    PROTOCOL_VERSION,
};
use super::session::{HelperSession, SessionEnd};
use crate::actions::{ActionPolicy, CancelToken, EntityExecutor, ExecRequest, ProgressSink};
use crate::authz::PolkitAuthority;

const AGENT_UID: u32 = 998;
const SUBJECT: Subject = Subject {
    pid: 4242,
    start_time: 777,
    uid: 1000,
};

struct Polkit {
    answer: Result<bool, String>,
    calls: AtomicUsize,
}

#[async_trait]
impl PolkitAuthority for Polkit {
    async fn check_authorization(&self, action: &str, subject: &UnixPeer) -> Result<bool, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(action.starts_with("dev.arcaneuplink."));
        assert_eq!(subject.pid, Some(SUBJECT.pid));
        assert_eq!(subject.process_start_time, Some(SUBJECT.start_time));
        self.answer.clone()
    }
}

struct Probe(Option<ObservedSubject>);

impl SubjectProbe for Probe {
    fn observe(&self, pid: u32) -> Option<ObservedSubject> {
        (pid == SUBJECT.pid).then_some(self.0).flatten()
    }
}

/// Reports progress every `step`, `items` times, unless cancelled.
struct SlowOperation {
    items: u64,
    step: Duration,
    calls: AtomicUsize,
    seen_cancel: AtomicBool,
    /// When set, the operation does not finish before this is notified.
    release: Option<Arc<Notify>>,
}

impl SlowOperation {
    fn new(items: u64, step: Duration) -> Self {
        Self {
            items,
            step,
            calls: AtomicUsize::new(0),
            seen_cancel: AtomicBool::new(false),
            release: None,
        }
    }
}

#[async_trait]
impl EntityExecutor for SlowOperation {
    fn capabilities(&self) -> ActionCapabilities {
        ActionCapabilities::all(Availability::Available)
    }

    async fn run(
        &self,
        request: ExecRequest,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<JobResult, ActionFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        for path in request.command.paths() {
            request.guard.check_path(path)?;
        }
        for done in 0..self.items {
            if cancel.is_cancelled() {
                self.seen_cancel.store(true, Ordering::SeqCst);
                return Err(ActionFailure::new(ActionErrorCode::Internal, "Stopped."));
            }
            tokio::time::sleep(self.step).await;
            progress.report(JobProgress {
                items_done: done + 1,
                ..JobProgress::default()
            });
        }
        if let Some(release) = &self.release {
            release.notified().await;
        }
        Ok(JobResult::Done)
    }
}

struct Harness {
    polkit: Arc<Polkit>,
    operation: Arc<SlowOperation>,
    session: HelperSession,
}

impl Harness {
    fn new(polkit: Result<bool, String>, observed: Option<ObservedSubject>) -> Self {
        Self::with_operation(polkit, observed, SlowOperation::new(1, Duration::ZERO))
    }

    fn with_operation(
        polkit: Result<bool, String>,
        observed: Option<ObservedSubject>,
        operation: SlowOperation,
    ) -> Self {
        let polkit = Arc::new(Polkit {
            answer: polkit,
            calls: AtomicUsize::new(0),
        });
        let operation = Arc::new(operation);
        let mut session = HelperSession::new(
            PeerGate::new(AGENT_UID),
            ActionPolicy::new(PathEnv::linux(), OsFlavor::Linux),
            SubjectAuthority::new(polkit.clone(), Arc::new(Probe(observed))),
            operation.clone(),
        );
        session.progress_interval = Duration::from_millis(1);
        Self {
            polkit,
            operation,
            session,
        }
    }

    fn agent() -> PeerCred {
        PeerCred {
            uid: AGENT_UID,
            pid: Some(10),
        }
    }
}

fn same_subject() -> Option<ObservedSubject> {
    Some(ObservedSubject {
        start_time: SUBJECT.start_time,
        uid: SUBJECT.uid,
    })
}

fn request(command: ActCommand) -> HelperRequest {
    HelperRequest {
        version: PROTOCOL_VERSION,
        job_id: JobId::generate(),
        subject: SUBJECT,
        command,
    }
}

fn delete(path: &str) -> ActCommand {
    ActCommand::DeletePaths(DeletePaths {
        paths: vec![path.into()],
        acknowledge_warning: true,
    })
}

/// Runs a session with the agent side scripted by `agent`, and returns the
/// replies the helper wrote.
async fn exchange<F, Fut>(
    harness: &Harness,
    peer: PeerCred,
    agent: F,
) -> (SessionEnd, Vec<HelperReply>)
where
    F: FnOnce(tokio::io::DuplexStream) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (helper_in, agent_out) = tokio::io::duplex(1 << 20);
    let (agent_in, helper_out) = tokio::io::duplex(1 << 20);
    let script = tokio::spawn(agent(agent_out));
    let end = harness.session.serve(peer, helper_in, helper_out).await;
    script.await.unwrap();
    let mut lines = LineReader::new(BufReader::new(agent_in));
    let mut replies = Vec::new();
    while let Ok(reply) = lines.read_json::<HelperReply>(MAX_REPLY_BYTES).await {
        replies.push(reply);
    }
    (end, replies)
}

type Script = Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// An agent that sends `request` and keeps the connection open long enough
/// for the job to finish (EOF would cancel it).
fn send(request: HelperRequest) -> impl FnOnce(tokio::io::DuplexStream) -> Script {
    move |mut stream| {
        Box::pin(async move {
            write_line(&mut stream, &request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = stream.shutdown().await;
        })
    }
}

fn done(replies: &[HelperReply]) -> &Result<JobResult, ActionFailure> {
    match replies.last() {
        Some(HelperReply::Done(result)) => result,
        other => panic!("the last reply must be Done, got {other:?}"),
    }
}

/// A reader that records whether it was ever polled.
struct Untouched(Arc<AtomicBool>);

impl AsyncRead for Untouched {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.0.store(true, Ordering::SeqCst);
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn another_account_is_refused_before_anything_is_read() {
    let harness = Harness::new(Ok(true), same_subject());
    let read = Arc::new(AtomicBool::new(false));
    let mut written = Vec::new();
    let end = harness
        .session
        .serve(
            PeerCred {
                uid: 1000,
                pid: Some(5),
            },
            Untouched(read.clone()),
            &mut written,
        )
        .await;
    assert_eq!(end, SessionEnd::PeerRefused);
    assert!(!read.load(Ordering::SeqCst));
    assert!(written.is_empty());
    assert_eq!(harness.polkit.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_polkit_refusal_runs_nothing() {
    let harness = Harness::new(Ok(false), same_subject());
    let (_, replies) = exchange(
        &harness,
        Harness::agent(),
        send(request(delete("/home/alice/a"))),
    )
    .await;
    assert_eq!(
        done(&replies).as_ref().unwrap_err().code,
        ActionErrorCode::AccessDenied
    );
    assert_eq!(harness.operation.calls.load(Ordering::SeqCst), 0);

    let harness = Harness::new(Err("no bus".into()), same_subject());
    let (_, replies) = exchange(
        &harness,
        Harness::agent(),
        send(request(delete("/home/alice/a"))),
    )
    .await;
    assert_eq!(
        done(&replies).as_ref().unwrap_err().code,
        ActionErrorCode::AccessDenied
    );
    assert_eq!(harness.operation.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_changed_subject_is_refused() {
    for observed in [
        None,
        Some(ObservedSubject {
            start_time: SUBJECT.start_time + 1,
            uid: SUBJECT.uid,
        }),
        Some(ObservedSubject {
            start_time: SUBJECT.start_time,
            uid: 0,
        }),
    ] {
        let harness = Harness::new(Ok(true), observed);
        let (_, replies) = exchange(
            &harness,
            Harness::agent(),
            send(request(delete("/home/alice/a"))),
        )
        .await;
        assert_eq!(
            done(&replies).as_ref().unwrap_err().code,
            ActionErrorCode::TargetChanged
        );
        assert_eq!(harness.operation.calls.load(Ordering::SeqCst), 0);
        assert_eq!(harness.polkit.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn a_protected_path_never_reaches_the_operation() {
    let harness = Harness::new(Ok(true), same_subject());
    for path in ["/etc/passwd", "/home/alice/../../etc/passwd", "/usr/bin"] {
        let (_, replies) = exchange(&harness, Harness::agent(), send(request(delete(path)))).await;
        assert_eq!(
            done(&replies).as_ref().unwrap_err().code,
            ActionErrorCode::Protected,
            "{path}"
        );
    }
    assert_eq!(harness.operation.calls.load(Ordering::SeqCst), 0);
    assert_eq!(harness.polkit.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_allowed_request_streams_progress_then_one_result() {
    // A result that is ready wins over pending progress, so the operation is
    // held until the agent side has read a progress line.
    let release = Arc::new(Notify::new());
    let mut operation = SlowOperation::new(5, Duration::from_millis(5));
    operation.release = Some(release.clone());
    let harness = Harness::with_operation(Ok(true), same_subject(), operation);
    let (helper_in, mut agent_out) = tokio::io::duplex(1 << 20);
    let (agent_in, helper_out) = tokio::io::duplex(1 << 20);
    write_line(&mut agent_out, &request(delete("/home/alice/a")))
        .await
        .unwrap();
    let session = harness.session.clone();
    let served =
        tokio::spawn(async move { session.serve(Harness::agent(), helper_in, helper_out).await });

    let mut lines = LineReader::new(BufReader::new(agent_in));
    let first = tokio::time::timeout(
        Duration::from_secs(10),
        lines.read_json::<HelperReply>(MAX_REPLY_BYTES),
    )
    .await
    .expect("no progress line arrived")
    .unwrap();
    assert!(matches!(first, HelperReply::Progress(_)), "{first:?}");
    release.notify_one();

    let end = served.await.unwrap();
    assert!(matches!(
        end,
        SessionEnd::Answered {
            outcome: "succeeded",
            ..
        }
    ));
    let mut replies = vec![first];
    while let Ok(reply) = lines.read_json::<HelperReply>(MAX_REPLY_BYTES).await {
        replies.push(reply);
    }
    assert_eq!(done(&replies), &Ok(JobResult::Done));
    assert_eq!(
        replies
            .iter()
            .filter(|reply| matches!(reply, HelperReply::Done(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn cancel_stops_a_long_operation() {
    let harness = Harness::with_operation(
        Ok(true),
        same_subject(),
        SlowOperation::new(1000, Duration::from_millis(10)),
    );
    let job = request(delete("/home/alice/a"));
    let (end, replies) = exchange(&harness, Harness::agent(), move |mut stream| async move {
        write_line(&mut stream, &job).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        write_line(&mut stream, &AgentControl::Cancel)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    })
    .await;
    assert!(matches!(
        end,
        SessionEnd::Answered {
            outcome: "cancelled",
            ..
        }
    ));
    assert!(done(&replies).is_err());
    assert!(harness.operation.seen_cancel.load(Ordering::SeqCst));
}

#[tokio::test]
async fn eof_from_the_agent_cancels_too() {
    let harness = Harness::with_operation(
        Ok(true),
        same_subject(),
        SlowOperation::new(1000, Duration::from_millis(10)),
    );
    let job = request(delete("/home/alice/a"));
    let (end, _) = exchange(&harness, Harness::agent(), move |mut stream| async move {
        write_line(&mut stream, &job).await.unwrap();
        drop(stream);
    })
    .await;
    assert!(matches!(
        end,
        SessionEnd::Answered {
            outcome: "cancelled",
            ..
        }
    ));
    assert!(harness.operation.seen_cancel.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_second_request_is_a_violation_that_cancels() {
    let harness = Harness::with_operation(
        Ok(true),
        same_subject(),
        SlowOperation::new(1000, Duration::from_millis(10)),
    );
    let first = request(delete("/home/alice/a"));
    let second = request(delete("/home/alice/b"));
    let (end, _) = exchange(&harness, Harness::agent(), move |mut stream| async move {
        write_line(&mut stream, &first).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        write_line(&mut stream, &second).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    })
    .await;
    assert!(matches!(
        end,
        SessionEnd::Answered {
            outcome: "protocol_violation",
            ..
        }
    ));
    assert_eq!(harness.operation.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_malformed_request_is_answered_and_runs_nothing() {
    let harness = Harness::new(Ok(true), same_subject());
    let mut wrong = request(delete("/home/alice/a"));
    wrong.version = 9;
    let (end, replies) = exchange(&harness, Harness::agent(), send(wrong)).await;
    assert!(matches!(end, SessionEnd::BadRequest(_)));
    assert_eq!(
        done(&replies).as_ref().unwrap_err().code,
        ActionErrorCode::Internal
    );
    assert_eq!(harness.polkit.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_policy_checks_kill_requests_on_live_facts_only() {
    // A kill names no path, so the request check passes and the operation
    // (which checks the live process) runs.
    let harness = Harness::new(Ok(true), same_subject());
    let kill = ActCommand::KillProcess(KillProcess {
        target: ProcessTarget {
            pid: 1,
            start: ProcessStart::NativeTicks(1),
            name: "systemd".into(),
            exe_path: None,
        },
        mode: KillMode::Force,
        acknowledge_warning: false,
    });
    let (_, replies) = exchange(&harness, Harness::agent(), send(request(kill))).await;
    assert_eq!(done(&replies), &Ok(JobResult::Done));
    assert_eq!(harness.polkit.calls.load(Ordering::SeqCst), 1);
}
