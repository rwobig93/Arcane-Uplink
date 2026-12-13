//! The executor against a scripted helper on an in-memory stream.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{BufReader, DuplexStream};
use uplink_core::entity_policy::{OsFlavor, PathEnv};
use uplink_proto::actions::{
    ActCommand, ActionErrorCode, Availability, DeletePaths, JobProgress, JobResult,
};

use super::*;
use crate::act_helper::protocol::{
    write_line, AgentControl, HelperReply, LineReader, ProtocolError, MAX_CONTROL_BYTES,
    MAX_REQUEST_BYTES,
};
use crate::actions::{ActionPolicy, CallerIdentity, TargetGuard};

type Script = Box<dyn FnOnce(DuplexStream) -> tokio::task::JoinHandle<()> + Send>;

struct FakeConnector {
    installed: bool,
    script: Mutex<Option<Script>>,
}

impl FakeConnector {
    fn missing() -> Self {
        Self {
            installed: false,
            script: Mutex::new(None),
        }
    }

    fn scripted<F, Fut>(helper: F) -> Self
    where
        F: FnOnce(DuplexStream) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        Self {
            installed: true,
            script: Mutex::new(Some(Box::new(move |stream| tokio::spawn(helper(stream))))),
        }
    }
}

#[async_trait]
impl HelperConnector for FakeConnector {
    fn installed(&self) -> bool {
        self.installed
    }

    async fn connect(&self) -> io::Result<Box<dyn HelperStream>> {
        let script = self.script.lock().take().expect("one connection per test");
        let (agent, helper) = tokio::io::duplex(1 << 16);
        script(helper);
        Ok(Box::new(agent))
    }
}

fn exec_request() -> ExecRequest {
    let command = ActCommand::DeletePaths(DeletePaths {
        paths: vec!["/home/alice/old.iso".into()],
        acknowledge_warning: false,
    });
    ExecRequest {
        command,
        caller: CallerIdentity {
            account: Account::Uid(1000),
            pid: Some(4242),
            start_time: Some(777),
            elevated: false,
            system: false,
        },
        guard: TargetGuard::new(ActionPolicy::new(PathEnv::linux(), OsFlavor::Linux), false),
    }
}

#[tokio::test]
async fn without_the_socket_everything_is_unavailable() {
    let executor = LinuxEntityExecutor::with_connector(FakeConnector::missing());
    let caps = executor.capabilities();
    for availability in [
        &caps.kill_process,
        &caps.control_service,
        &caps.delete_paths,
        &caps.find_lock_holders,
        &caps.force_delete,
        &caps.measure_tree,
        &caps.deleted_open_files,
    ] {
        assert_eq!(availability, &Availability::unavailable(HELPER_MISSING));
    }
    let failure = executor
        .run(exec_request(), ProgressSink::discard(), CancelToken::new())
        .await
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Unsupported);
    assert_eq!(failure.message, HELPER_MISSING);
}

#[tokio::test]
async fn with_the_socket_the_helper_capabilities_apply() {
    let executor = LinuxEntityExecutor::with_connector(FakeConnector::scripted(|_stream| async {}));
    assert_eq!(executor.capabilities(), helper_capabilities());
}

#[tokio::test]
async fn progress_lines_reach_the_job_and_the_result_returns() {
    let seen = Arc::new(Mutex::new(None));
    let seen_by_helper = seen.clone();
    let executor =
        LinuxEntityExecutor::with_connector(FakeConnector::scripted(move |stream| async move {
            let (reader, mut writer) = tokio::io::split(stream);
            let mut lines = LineReader::new(BufReader::new(reader));
            let request = lines.read_request().await.unwrap();
            *seen_by_helper.lock() = Some(request);
            for done in 1..=2 {
                let progress = HelperReply::Progress(JobProgress {
                    items_done: done,
                    ..JobProgress::default()
                });
                write_line(&mut writer, &progress).await.unwrap();
            }
            write_line(&mut writer, &HelperReply::Done(Ok(JobResult::Done)))
                .await
                .unwrap();
        }));
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink_reports = reports.clone();
    let sink = ProgressSink::new(move |progress| sink_reports.lock().push(progress.items_done));
    let result = executor
        .run(exec_request(), sink, CancelToken::new())
        .await
        .unwrap();
    assert_eq!(result, JobResult::Done);
    assert_eq!(*reports.lock(), vec![1, 2]);
    let request = seen.lock().clone().unwrap();
    assert_eq!(
        request.subject,
        Subject {
            pid: 4242,
            start_time: 777,
            uid: 1000
        }
    );
    assert_eq!(request.command, exec_request().command);
}

#[tokio::test]
async fn a_cancelled_job_sends_cancel_and_takes_the_final_reply() {
    let got_cancel = Arc::new(Mutex::new(false));
    let helper_saw = got_cancel.clone();
    let executor =
        LinuxEntityExecutor::with_connector(FakeConnector::scripted(move |stream| async move {
            let (reader, mut writer) = tokio::io::split(stream);
            let mut lines = LineReader::new(BufReader::new(reader));
            lines
                .read_json::<serde_json::Value>(MAX_REQUEST_BYTES)
                .await
                .unwrap();
            let control = lines.read_json::<AgentControl>(MAX_CONTROL_BYTES).await;
            *helper_saw.lock() = matches!(control, Ok(AgentControl::Cancel));
            let failure = ActionFailure::new(ActionErrorCode::Internal, "Stopped.");
            let _ = write_line(&mut writer, &HelperReply::Done(Err(failure))).await;
        }));
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        trigger.cancel();
    });
    let failure = executor
        .run(exec_request(), ProgressSink::discard(), cancel)
        .await
        .unwrap_err();
    assert_eq!(failure.message, "Stopped.");
    assert!(*got_cancel.lock());
}

#[tokio::test]
async fn a_helper_that_ignores_cancel_is_dropped_after_the_grace() {
    let closed = Arc::new(Mutex::new(false));
    let helper_closed = closed.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let executor =
        LinuxEntityExecutor::with_connector(FakeConnector::scripted(move |stream| async move {
            let (reader, _writer) = tokio::io::split(stream);
            let mut lines = LineReader::new(BufReader::new(reader));
            lines
                .read_json::<serde_json::Value>(MAX_REQUEST_BYTES)
                .await
                .unwrap();
            // Ignores Cancel and waits for the agent to hang up.
            loop {
                match lines.read_json::<AgentControl>(MAX_CONTROL_BYTES).await {
                    Ok(_) => continue,
                    Err(ProtocolError::Closed) => break,
                    Err(_) => break,
                }
            }
            *helper_closed.lock() = true;
            let _ = done_tx.send(());
        }))
        .with_cancel_grace(Duration::from_millis(50));
    let cancel = CancelToken::new();
    cancel.cancel();
    let failure = executor
        .run(exec_request(), ProgressSink::discard(), cancel)
        .await
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::Internal);
    tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(*closed.lock());
}

#[tokio::test]
async fn a_caller_without_a_pinned_process_is_refused() {
    let executor = LinuxEntityExecutor::with_connector(FakeConnector::scripted(|_stream| async {}));
    let mut request = exec_request();
    request.caller.start_time = None;
    let failure = executor
        .run(request, ProgressSink::discard(), CancelToken::new())
        .await
        .unwrap_err();
    assert_eq!(failure.code, ActionErrorCode::AccessDenied);
}
