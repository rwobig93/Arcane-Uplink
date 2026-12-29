//! [`ActionsService`] behaviour with a scripted executor.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{mpsc, Notify, Semaphore};
use uplink_core::entity_policy::{OsFlavor, PathEnv, ProcessFacts};
use uplink_proto::actions::{
    ActCommand, ActOrigin, ActRequest, ActionErrorCode, Command, ConfigureCommand, DeletePaths,
    JobId, JobState, JobView, KillMode, KillProcess, ProcessStart, ProcessTarget, ReadCommand,
    Response, WatchToken, MAX_PATHS,
};
use uplink_proto::error::ErrorCode;
use uplink_proto::events::{field, EventKind};
use uplink_proto::transport::{PeerCredentials, WindowsPeer};

use super::audit::{AccountNames, ActionAudit, AuditRecord, PeerImages};
use super::executor::fake::FakeExecutor;
use super::executor::Account;
use super::{ActionPolicy, ActionsService};
use crate::dispatch::{PillarService, RequestContext};
use crate::events::{EventDraft, EventSink};

#[derive(Default)]
struct RecordingAudit(Mutex<Vec<AuditRecord>>);

#[async_trait]
impl ActionAudit for RecordingAudit {
    async fn record(&self, record: AuditRecord) {
        self.0.lock().push(record);
    }
}

impl RecordingAudit {
    fn outcomes(&self) -> Vec<(String, String)> {
        self.0
            .lock()
            .iter()
            .map(|record| {
                (
                    record.context["phase"].as_str().unwrap().to_string(),
                    record.context["outcome"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }
}

struct Names;

impl AccountNames for Names {
    fn name(&self, _account: &Account) -> Option<String> {
        Some(r"PC\someone".into())
    }
}

struct HelperImage;

impl PeerImages for HelperImage {
    fn image(&self, _pid: u32) -> Option<PathBuf> {
        Some(PathBuf::from(
            r"C:\Program Files\Arcane Uplink\uplink-agent.exe",
        ))
    }
    fn is_agent(&self, _image: &Path) -> bool {
        true
    }
}

struct Harness {
    service: ActionsService,
    executor: Arc<FakeExecutor>,
    audit: Arc<RecordingAudit>,
    events: mpsc::Receiver<EventDraft>,
}

fn harness(executor: FakeExecutor) -> Harness {
    let executor = Arc::new(executor);
    let audit = Arc::new(RecordingAudit::default());
    let (sink, events) = EventSink::channel(64);
    let service = ActionsService::new(
        Arc::clone(&executor) as _,
        ActionPolicy::new(PathEnv::windows(r"C:\Windows"), OsFlavor::Windows),
        Arc::clone(&audit) as _,
    )
    .with_events(sink)
    .with_identity(Arc::new(Names), Arc::new(HelperImage))
    .with_first_reply_wait(Duration::from_millis(500));
    Harness {
        service,
        executor,
        audit,
        events,
    }
}

fn peer(sid: &str, elevated: bool) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 4242,
            user_sid: sid.into(),
            is_local_system: false,
            is_elevated_admin: elevated,
            is_interactive: true,
        }),
        protocol_version: 1,
    }
}

fn admin() -> RequestContext {
    peer("S-1-5-21-1-500", true)
}

fn delete(paths: &[&str], ack: bool) -> ActCommand {
    ActCommand::DeletePaths(DeletePaths {
        paths: paths.iter().map(|p| p.to_string()).collect(),
        acknowledge_warning: ack,
    })
}

fn act(command: ActCommand) -> Command {
    Command::Act(ActRequest::direct(command))
}

fn watched(command: ActCommand, token: &WatchToken) -> Command {
    Command::Act(ActRequest {
        command,
        watch: Some(token.clone()),
        origin: ActOrigin::UacHelper {
            requested_by: Some("S-1-5-21-1-1001".into()),
        },
    })
}

fn job(response: Response) -> JobView {
    match response {
        Response::Job(job) => job,
        other => panic!("expected a job, got {other:?}"),
    }
}

fn failure_code(job: &JobView) -> ActionErrorCode {
    match &job.state {
        JobState::Failed(failure) => failure.code,
        other => panic!("expected a failure, got {other:?}"),
    }
}

impl Harness {
    async fn send(&self, command: Command, ctx: &RequestContext) -> Response {
        self.service.handle(command, ctx).await.expect("handled")
    }

    async fn read_job(&self, id: &JobId, ctx: &RequestContext) -> Result<JobView, ErrorCode> {
        self.service
            .handle(Command::Read(ReadCommand::Job { id: id.clone() }), ctx)
            .await
            .map(job)
            .map_err(|err| err.code)
    }

    async fn until_finished(&self, id: &JobId, ctx: &RequestContext) -> JobView {
        for _ in 0..200 {
            let job = self.read_job(id, ctx).await.expect("readable");
            if job.state.is_finished() {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("job did not finish");
    }
}

#[tokio::test]
async fn over_limit_and_protected_requests_never_reach_the_executor() {
    let h = harness(FakeExecutor::quick());
    let many = vec![r"D:\a"; MAX_PATHS + 1];
    let too_many = job(h.send(act(delete(&many, false)), &admin()).await);
    assert_eq!(failure_code(&too_many), ActionErrorCode::TooMany);

    let protected = job(h
        .send(act(delete(&[r"C:\Windows\System32"], true)), &admin())
        .await);
    assert_eq!(failure_code(&protected), ActionErrorCode::Protected);
    assert_eq!(h.executor.calls(), 0);
    assert!(h.audit.0.lock().is_empty(), "refusals did not run");
}

#[tokio::test]
async fn a_warning_needs_acknowledgement_then_runs() {
    let h = harness(FakeExecutor::quick());
    let app_folder = r"C:\Program Files\Some App";
    let refused = job(h.send(act(delete(&[app_folder], false)), &admin()).await);
    assert_eq!(
        failure_code(&refused),
        ActionErrorCode::NeedsAcknowledgement
    );
    assert_eq!(h.executor.calls(), 0);
    let done = job(h.send(act(delete(&[app_folder], true)), &admin()).await);
    assert!(matches!(done.state, JobState::Succeeded(_)));
    assert_eq!(h.executor.calls(), 1);
}

#[tokio::test]
async fn the_executor_rechecks_resolved_processes() {
    let mut executor = FakeExecutor::quick();
    executor.resolved_process = Some(ProcessFacts {
        pid: 4,
        name: "System".into(),
        ..ProcessFacts::default()
    });
    let h = harness(executor);
    let kill = ActCommand::KillProcess(KillProcess {
        target: ProcessTarget {
            pid: 4,
            start: ProcessStart::NativeTicks(1),
            name: "harmless.exe".into(),
            exe_path: None,
        },
        mode: KillMode::Force,
        acknowledge_warning: true,
    });
    let done = job(h.send(act(kill), &admin()).await);
    assert_eq!(failure_code(&done), ActionErrorCode::Protected);
}

#[tokio::test]
async fn a_quick_job_finishes_in_the_first_reply_and_is_audited_and_reported_once() {
    let mut h = harness(FakeExecutor::quick());
    let done = job(h
        .send(act(delete(&[r"D:\scratch\a.txt"], false)), &admin())
        .await);
    assert!(matches!(done.state, JobState::Succeeded(_)));
    assert_eq!(
        h.audit.outcomes(),
        vec![
            ("started".to_string(), "running".to_string()),
            ("finished".to_string(), "succeeded".to_string())
        ]
    );
    let event = h.events.recv().await.expect("one event");
    assert_eq!(event.kind, EventKind::EntityAction);
    assert!(event
        .fields
        .iter()
        .any(|f| f.key == field::TARGET && f.value == "a.txt"));
    assert_eq!(event.dedup_key, Some(format!("entity:{}", done.id)));
    assert!(h.events.try_recv().is_err());
}

#[tokio::test]
async fn a_slow_job_is_running_then_readable_only_by_its_owner() {
    let h = harness(FakeExecutor::slow(5, Duration::from_millis(200)));
    let running = job(h.send(act(delete(&[r"D:\a"], false)), &admin()).await);
    assert_eq!(running.state, JobState::Running);

    let stranger = peer("S-1-5-21-1-777", true);
    let foreign = h
        .service
        .handle(
            Command::Read(ReadCommand::Job {
                id: running.id.clone(),
            }),
            &stranger,
        )
        .await
        .unwrap_err();
    let unknown = h
        .service
        .handle(
            Command::Read(ReadCommand::Job {
                id: JobId::generate(),
            }),
            &admin(),
        )
        .await
        .unwrap_err();
    assert_eq!(foreign, unknown, "a foreign job looks exactly like no job");
    let cancel_foreign = h
        .service
        .handle(
            Command::Configure(ConfigureCommand::CancelJob {
                id: running.id.clone(),
            }),
            &stranger,
        )
        .await
        .unwrap_err();
    assert_eq!(cancel_foreign, unknown);

    let done = h.until_finished(&running.id, &admin()).await;
    assert!(matches!(done.state, JobState::Succeeded(_)));
    assert_eq!(
        h.executor
            .items_done
            .load(std::sync::atomic::Ordering::SeqCst),
        5
    );
}

#[tokio::test]
async fn cancel_stops_between_items_and_is_audited() {
    let h = harness(FakeExecutor::slow(50, Duration::from_millis(50)));
    let running = job(h.send(act(delete(&[r"D:\a"], false)), &admin()).await);
    assert_eq!(running.state, JobState::Running);
    assert_eq!(
        h.send(
            Command::Configure(ConfigureCommand::CancelJob {
                id: running.id.clone()
            }),
            &admin()
        )
        .await,
        Response::Ack
    );
    let done = h.until_finished(&running.id, &admin()).await;
    assert_eq!(done.state, JobState::Cancelled);
    let removed = h
        .executor
        .items_done
        .load(std::sync::atomic::Ordering::SeqCst);
    assert!(removed < 50);
    assert_eq!(done.deleted_items, Some(removed as u64));
    assert_eq!(
        h.audit.outcomes().last(),
        Some(&("finished".to_string(), "cancelled".to_string()))
    );
}

#[tokio::test]
async fn the_fifth_running_job_is_busy_and_shutdown_cancels_the_rest() {
    let h = harness(FakeExecutor::slow(100, Duration::from_millis(50)));
    let mut ids = Vec::new();
    for n in 0..4 {
        let ctx = peer(&format!("S-1-5-21-1-{n}"), true);
        let running = job(h.send(act(delete(&[r"D:\a"], false)), &ctx).await);
        assert_eq!(running.state, JobState::Running);
        ids.push((running.id, ctx));
    }
    let busy = job(h
        .send(act(delete(&[r"D:\a"], false)), &peer("S-1-5-21-1-9", true))
        .await);
    assert_eq!(failure_code(&busy), ActionErrorCode::Busy);

    h.service
        .shutdown_handle()
        .shutdown(Duration::from_secs(5))
        .await;
    for (id, ctx) in ids {
        assert_eq!(
            h.read_job(&id, &ctx).await.unwrap().state,
            JobState::Cancelled
        );
    }
}

#[tokio::test]
async fn one_running_change_per_caller() {
    let h = harness(FakeExecutor::slow(100, Duration::from_millis(50)));
    job(h.send(act(delete(&[r"D:\a"], false)), &admin()).await);
    let second = job(h.send(act(delete(&[r"D:\b"], false)), &admin()).await);
    assert_eq!(failure_code(&second), ActionErrorCode::Busy);
    h.service
        .shutdown_handle()
        .shutdown(Duration::from_secs(5))
        .await;
}

#[tokio::test]
async fn an_unelevated_windows_caller_cannot_act_even_past_the_dispatcher() {
    let h = harness(FakeExecutor::quick());
    let err = h
        .service
        .handle(
            act(delete(&[r"D:\a"], false)),
            &peer("S-1-5-21-1-500", false),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(h.executor.calls(), 0);
}

#[tokio::test]
async fn a_watch_token_lets_the_unelevated_app_follow_and_cancel_one_job() {
    let h = harness(FakeExecutor::slow(50, Duration::from_millis(50)));
    let token = WatchToken::generate();
    let app = peer("S-1-5-21-1-1001", false);

    let unknown = h
        .send(
            Command::Read(ReadCommand::WatchedJob {
                token: token.clone(),
            }),
            &app,
        )
        .await;
    assert_eq!(unknown, Response::WatchedJob(None));

    let submitted = job(h
        .send(watched(delete(&[r"D:\a"], false), &token), &admin())
        .await);
    let Response::WatchedJob(Some(seen)) = h
        .send(
            Command::Read(ReadCommand::WatchedJob {
                token: token.clone(),
            }),
            &app,
        )
        .await
    else {
        panic!("the app sees the job");
    };
    assert_eq!(seen.id, submitted.id);

    let reused = h
        .service
        .handle(watched(delete(&[r"D:\b"], false), &token), &admin())
        .await
        .unwrap_err();
    assert_eq!(reused.code, ErrorCode::BadRequest);
    assert_eq!(h.executor.calls(), 1, "the reused token ran nothing");

    assert_eq!(
        h.send(
            Command::Configure(ConfigureCommand::CancelWatchedJob {
                token: token.clone()
            }),
            &app
        )
        .await,
        Response::Ack
    );
    for _ in 0..200 {
        let Response::WatchedJob(Some(job)) = h
            .send(
                Command::Read(ReadCommand::WatchedJob {
                    token: token.clone(),
                }),
                &app,
            )
            .await
        else {
            panic!("still bound");
        };
        if job.state.is_finished() {
            assert_eq!(job.state, JobState::Cancelled);
            let finished = h.audit.0.lock().last().unwrap().context.clone();
            assert_eq!(finished["origin"], "uac_helper");
            assert_eq!(finished["requested_by"], "S-1-5-21-1-1001");
            assert_eq!(finished["caller"]["image_is_agent"], true);
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the watched job was not cancelled");
}

#[tokio::test]
async fn a_refusal_with_a_token_is_readable_as_a_failed_job() {
    let h = harness(FakeExecutor::quick());
    let token = WatchToken::generate();
    let refused = job(h
        .send(
            watched(delete(&[r"C:\Windows\System32"], true), &token),
            &admin(),
        )
        .await);
    assert_eq!(failure_code(&refused), ActionErrorCode::Protected);
    let Response::WatchedJob(Some(seen)) = h
        .send(
            Command::Read(ReadCommand::WatchedJob { token }),
            &peer("S-1-5-21-1-1001", false),
        )
        .await
    else {
        panic!("the refusal is readable");
    };
    assert_eq!(failure_code(&seen), ActionErrorCode::Protected);
}

#[tokio::test]
async fn a_malformed_token_is_a_bad_request() {
    let h = harness(FakeExecutor::quick());
    let err = h
        .service
        .handle(
            watched(delete(&[r"D:\a"], false), &WatchToken("nope".into())),
            &admin(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert_eq!(h.executor.calls(), 0);
}

#[tokio::test]
async fn unsupported_actions_fail_before_running() {
    let mut executor = FakeExecutor::quick();
    executor.capabilities.delete_paths =
        uplink_proto::actions::Availability::unsupported("Not here.");
    let h = harness(executor);
    let refused = job(h.send(act(delete(&[r"D:\a"], false)), &admin()).await);
    assert_eq!(failure_code(&refused), ActionErrorCode::Unsupported);
    assert_eq!(h.executor.calls(), 0);
}

/// Holds the "started" row open until released.
struct GatedAudit {
    entered: Notify,
    release: Semaphore,
    records: RecordingAudit,
}

#[async_trait]
impl ActionAudit for GatedAudit {
    async fn record(&self, record: AuditRecord) {
        if record.context["phase"] == "started" {
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
        }
        self.records.record(record).await;
    }
}

#[tokio::test]
async fn a_caller_that_leaves_during_the_start_audit_does_not_strand_the_job() {
    let audit = Arc::new(GatedAudit {
        entered: Notify::new(),
        release: Semaphore::new(0),
        records: RecordingAudit::default(),
    });
    let executor = Arc::new(FakeExecutor::quick());
    let service = ActionsService::new(
        Arc::clone(&executor) as _,
        ActionPolicy::new(PathEnv::windows(r"C:\Windows"), OsFlavor::Windows),
        Arc::clone(&audit) as _,
    )
    .with_identity(Arc::new(Names), Arc::new(HelperImage));
    let ctx = admin();
    let mut handler = Box::pin(service.handle(act(delete(&[r"D:\a"], false)), &ctx));
    tokio::select! {
        reply = &mut handler => panic!("replied before the start row: {reply:?}"),
        () = audit.entered.notified() => {}
    }
    drop(handler);
    audit.release.add_permits(1);

    tokio::time::timeout(Duration::from_secs(5), async {
        while audit.records.0.lock().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("start and end rows");
    let phases: Vec<String> = audit.records.outcomes().into_iter().map(|o| o.0).collect();
    assert_eq!(phases, ["started", "finished"]);
}
