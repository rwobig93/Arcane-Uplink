//! One running entity action: where it runs, how it is followed and how it is cancelled.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc::Sender;
use iced::futures::future::BoxFuture;
use iced::futures::SinkExt;
use uplink_core::entity_policy::PathEnv;
use uplink_proto::actions::{
    ActRequest, JobId, JobProgress, JobResult, JobState, JobView, WatchToken,
};

use super::agent::ActionsApi;
use super::elevated::ActionElevator;
use super::local::LocalExecutor;
use super::messages::ActionError;
use super::plan::Route;
use super::target::{EntityTarget, EntityVerb, JobOptions};
use crate::client::Failure;

/// How often a running job is read back from the service.
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How long a watched job may stay unknown after the helper reported success.
pub const WATCH_GRACE: Duration = Duration::from_secs(10);
/// Consecutive failed reads that end the wait with a connection-lost result.
const POLL_FAILURES_BEFORE_LOSS: u32 = 2;

/// Timing of the follow loop; tests shorten it.
#[derive(Debug, Clone, Copy)]
pub struct PollTiming {
    pub interval: Duration,
    pub watch_grace: Duration,
}

impl Default for PollTiming {
    fn default() -> Self {
        Self {
            interval: POLL_INTERVAL,
            watch_grace: WATCH_GRACE,
        }
    }
}

/// What the owner of a job hears.
#[derive(Debug, Clone, PartialEq)]
pub enum JobEvent {
    /// The system's approval prompt is showing; the job cannot be cancelled until it is answered.
    AwaitingApproval,
    Progress(JobProgress),
    Finished(Box<JobFinish>),
}

/// How a job ended, with what it acted on so the owner can update its own state.
#[derive(Debug, Clone, PartialEq)]
pub struct JobFinish {
    pub target: EntityTarget,
    pub verb: EntityVerb,
    pub result: Result<JobResult, ActionError>,
}

/// State shared between a job's runner and the handle its owner keeps.
#[derive(Default)]
struct JobShared {
    cancel_requested: AtomicBool,
    cancel_sent: AtomicBool,
    awaiting_approval: AtomicBool,
    job_id: Mutex<Option<JobId>>,
    token: Mutex<Option<WatchToken>>,
}

/// The owner's grip on a started job.
#[derive(Clone)]
pub struct JobHandle {
    route: Route,
    shared: Arc<JobShared>,
}

impl std::fmt::Debug for JobHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobHandle")
            .field("route", &self.route)
            .finish()
    }
}

impl JobHandle {
    pub fn route(&self) -> &Route {
        &self.route
    }

    /// Cancel is offered once the job runs; the approval prompt belongs to Windows.
    pub fn can_cancel(&self) -> bool {
        !self.shared.awaiting_approval.load(Ordering::Relaxed)
    }

    /// Asks the route to stop the job; sends the cancel at most once.
    pub(crate) async fn cancel(&self, api: &dyn ActionsApi) {
        self.shared.cancel_requested.store(true, Ordering::SeqCst);
        send_cancel(api, &self.route, &self.shared).await;
    }
}

async fn send_cancel(api: &dyn ActionsApi, route: &Route, shared: &JobShared) {
    match route {
        Route::Local | Route::Unavailable { .. } => {}
        Route::Agent => {
            let id = shared.job_id.lock().ok().and_then(|id| id.clone());
            if let Some(id) = id {
                if !shared.cancel_sent.swap(true, Ordering::SeqCst) {
                    let _ = api.cancel_job(id).await;
                }
            }
        }
        Route::ElevatedHelper => {
            let token = shared.token.lock().ok().and_then(|token| token.clone());
            if let Some(token) = token {
                if !shared.cancel_sent.swap(true, Ordering::SeqCst) {
                    let _ = api.cancel_watched_job(token).await;
                }
            }
        }
    }
}

/// What the runner needs to start one job.
pub(crate) struct JobRequest {
    pub target: EntityTarget,
    pub verb: EntityVerb,
    pub route: Route,
    pub options: JobOptions,
}

/// Runs jobs on their route.
#[derive(Clone)]
pub struct JobRunner {
    pub api: Arc<dyn ActionsApi>,
    pub elevator: Option<Arc<dyn ActionElevator>>,
    pub timing: PollTiming,
    pub paths: PathEnv,
}

impl JobRunner {
    pub(crate) fn handle_for(route: &Route) -> JobHandle {
        JobHandle {
            route: route.clone(),
            shared: Arc::default(),
        }
    }

    /// Runs the job and reports through `out` until it finishes.
    pub(crate) async fn run(
        &self,
        request: JobRequest,
        handle: JobHandle,
        out: &mut Sender<JobEvent>,
    ) {
        let result = match &request.route {
            Route::Local => self.run_local(&request, &handle, out).await,
            Route::Agent => self.run_agent(&request, &handle, out).await,
            Route::ElevatedHelper => self.run_helper(&request, &handle, out).await,
            Route::Unavailable { reason } => Err(ActionError::new(
                uplink_proto::actions::ActionErrorCode::Unsupported,
                reason.clone(),
            )),
        };
        let _ = out
            .send(JobEvent::Finished(Box::new(JobFinish {
                target: request.target,
                verb: request.verb,
                result,
            })))
            .await;
    }

    async fn run_local(
        &self,
        request: &JobRequest,
        handle: &JobHandle,
        out: &mut Sender<JobEvent>,
    ) -> Result<JobResult, ActionError> {
        let cancel = Arc::new(AtomicBool::new(false));
        let executor = LocalExecutor::new(cancel.clone(), self.paths.clone());
        let (target, verb) = (request.target.clone(), request.verb.clone());
        let progress = Mutex::new(out.clone());
        let work = tokio::task::spawn_blocking(move || {
            executor.run(&target, &verb, &|update| {
                if let Ok(mut sender) = progress.lock() {
                    let _ = sender.try_send(JobEvent::Progress(update));
                }
            })
        });
        tokio::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => {
                    return done.unwrap_or_else(|_| {
                        Err(ActionError::new(
                            uplink_proto::actions::ActionErrorCode::Internal,
                            super::messages::code_message(uplink_proto::actions::ActionErrorCode::Internal),
                        ))
                    });
                }
                () = tokio::time::sleep(self.timing.interval) => {
                    if handle.shared.cancel_requested.load(Ordering::SeqCst) {
                        cancel.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    }

    async fn run_agent(
        &self,
        request: &JobRequest,
        handle: &JobHandle,
        out: &mut Sender<JobEvent>,
    ) -> Result<JobResult, ActionError> {
        let command = request.target.command(&request.verb, request.options)?;
        let view = self
            .api
            .act(ActRequest::direct(command))
            .await
            .map_err(|failure| ActionError::from_client(&failure))?;
        if let Ok(mut id) = handle.shared.job_id.lock() {
            *id = Some(view.id.clone());
        }
        if handle.shared.cancel_requested.load(Ordering::SeqCst) {
            send_cancel(&*self.api, &handle.route, &handle.shared).await;
        }
        let id = view.id.clone();
        let api = self.api.clone();
        let fetch = move || -> BoxFuture<'static, Result<Option<JobView>, Failure>> {
            let (api, id) = (api.clone(), id.clone());
            Box::pin(async move { api.job(id).await.map(Some) })
        };
        self.follow(Some(view), fetch, false, handle, out).await
    }

    async fn run_helper(
        &self,
        request: &JobRequest,
        handle: &JobHandle,
        out: &mut Sender<JobEvent>,
    ) -> Result<JobResult, ActionError> {
        let command = request.target.command(&request.verb, request.options)?;
        let Some(elevator) = self.elevator.clone() else {
            return Err(ActionError::new(
                uplink_proto::actions::ActionErrorCode::Unsupported,
                super::messages::HELPER_MISSING,
            ));
        };
        handle
            .shared
            .awaiting_approval
            .store(true, Ordering::Relaxed);
        let _ = out.send(JobEvent::AwaitingApproval).await;
        let submitted = tokio::task::spawn_blocking(move || elevator.submit(command))
            .await
            .map_err(|_| ActionError::not_received())?;
        handle
            .shared
            .awaiting_approval
            .store(false, Ordering::Relaxed);
        let token = submitted.map_err(|error| ActionError::from_elevated(&error))?;
        if let Ok(mut slot) = handle.shared.token.lock() {
            *slot = Some(token.clone());
        }
        if handle.shared.cancel_requested.load(Ordering::SeqCst) {
            send_cancel(&*self.api, &handle.route, &handle.shared).await;
        }
        let api = self.api.clone();
        let fetch = move || -> BoxFuture<'static, Result<Option<JobView>, Failure>> {
            let (api, token) = (api.clone(), token.clone());
            Box::pin(async move { api.watched_job(token).await })
        };
        self.follow(None, fetch, true, handle, out).await
    }

    /// Reads the job until it ends. One failed read is tolerated; the second in a row means the
    /// connection is gone. For a watched job, an unknown job past the grace period means the
    /// service never received it.
    async fn follow(
        &self,
        first: Option<JobView>,
        fetch: impl Fn() -> BoxFuture<'static, Result<Option<JobView>, Failure>>,
        watched: bool,
        handle: &JobHandle,
        out: &mut Sender<JobEvent>,
    ) -> Result<JobResult, ActionError> {
        let started = Instant::now();
        let mut failures = 0u32;
        let mut last_progress: Option<JobProgress> = None;
        let mut view = first;
        loop {
            if let Some(job) = view.take() {
                match job.state {
                    JobState::Succeeded(result) => return Ok(result),
                    JobState::Failed(failure) => return Err(ActionError::from_failure(failure)),
                    JobState::Cancelled => return Err(ActionError::cancelled(job.deleted_items)),
                    JobState::Running => {
                        if job.progress.is_some() && job.progress != last_progress {
                            last_progress = job.progress.clone();
                            if let Some(progress) = job.progress {
                                let _ = out.send(JobEvent::Progress(progress)).await;
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(self.timing.interval).await;
            if handle.shared.cancel_requested.load(Ordering::SeqCst) {
                send_cancel(&*self.api, &handle.route, &handle.shared).await;
            }
            match fetch().await {
                Ok(Some(job)) => {
                    failures = 0;
                    view = Some(job);
                }
                Ok(None) => {
                    failures = 0;
                    if watched && started.elapsed() > self.timing.watch_grace {
                        return Err(ActionError::not_received());
                    }
                }
                Err(_) => {
                    failures += 1;
                    if failures >= POLL_FAILURES_BEFORE_LOSS {
                        return Err(ActionError::connection_lost());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;

    use iced::futures::channel::mpsc;
    use uplink_proto::actions::{
        ActCommand, ActionCapabilities, ActionErrorCode, ActionFailure, DeleteReport, JobKind,
    };

    use super::*;
    use crate::entity::messages::ApprovalOutcome;
    use crate::platform::elevated_request::ElevatedActionError;

    /// Scripted service: replies are taken from queues, calls are recorded.
    #[derive(Default)]
    pub struct FakeApi {
        pub act_reply: Mutex<Option<Result<JobView, Failure>>>,
        pub job_replies: Mutex<VecDeque<Result<JobView, Failure>>>,
        pub watched_replies: Mutex<VecDeque<Result<Option<JobView>, Failure>>>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeApi {
        fn note(&self, call: &str) {
            self.calls.lock().unwrap().push(call.to_owned());
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ActionsApi for FakeApi {
        fn capabilities(&self) -> BoxFuture<'_, Result<ActionCapabilities, Failure>> {
            Box::pin(async { Ok(ActionCapabilities::default()) })
        }

        fn act(&self, _request: ActRequest) -> BoxFuture<'_, Result<JobView, Failure>> {
            self.note("act");
            let reply = self.act_reply.lock().unwrap().take().expect("act reply");
            Box::pin(async move { reply })
        }

        fn job(&self, _id: JobId) -> BoxFuture<'_, Result<JobView, Failure>> {
            self.note("job");
            let reply = self
                .job_replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("job reply");
            Box::pin(async move { reply })
        }

        fn watched_job(
            &self,
            _token: WatchToken,
        ) -> BoxFuture<'_, Result<Option<JobView>, Failure>> {
            self.note("watched");
            let reply = self
                .watched_replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(None));
            Box::pin(async move { reply })
        }

        fn cancel_job(&self, _id: JobId) -> BoxFuture<'_, Result<(), Failure>> {
            self.note("cancel_job");
            Box::pin(async { Ok(()) })
        }

        fn cancel_watched_job(&self, _token: WatchToken) -> BoxFuture<'_, Result<(), Failure>> {
            self.note("cancel_watched");
            Box::pin(async { Ok(()) })
        }
    }

    pub struct FakeElevator {
        pub result: Mutex<Option<Result<WatchToken, ElevatedActionError>>>,
        pub calls: Mutex<u32>,
    }

    impl FakeElevator {
        pub fn approving() -> Self {
            let token = WatchToken::generate();
            Self {
                result: Mutex::new(Some(Ok(token.clone()))),
                calls: Mutex::new(0),
            }
        }

        pub fn failing(error: ElevatedActionError) -> Self {
            Self {
                result: Mutex::new(Some(Err(error))),
                calls: Mutex::new(0),
            }
        }
    }

    impl ActionElevator for FakeElevator {
        fn submit(&self, _command: ActCommand) -> Result<WatchToken, ElevatedActionError> {
            *self.calls.lock().unwrap() += 1;
            self.result.lock().unwrap().take().expect("one submit")
        }
    }

    pub fn view(state: JobState) -> JobView {
        JobView {
            id: JobId::generate(),
            kind: JobKind::DeletePaths,
            state,
            progress: None,
            started_at_ms: 1,
            finished_at_ms: None,
            deleted_items: None,
        }
    }

    pub fn delete_target() -> EntityTarget {
        EntityTarget::Paths(vec![crate::entity::plan::tests::windows_path()])
    }

    fn fast() -> PollTiming {
        PollTiming {
            interval: Duration::from_millis(5),
            watch_grace: Duration::from_millis(60),
        }
    }

    fn runner(api: Arc<FakeApi>, elevator: Option<Arc<dyn ActionElevator>>) -> JobRunner {
        JobRunner {
            api,
            elevator,
            timing: fast(),
            paths: PathEnv::for_os(uplink_core::entity_policy::OsFlavor::current()),
        }
    }

    fn drive(runner: &JobRunner, route: Route, handle: JobHandle) -> Vec<JobEvent> {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (mut tx, mut rx) = mpsc::channel(64);
        rt.block_on(runner.run(
            JobRequest {
                target: delete_target(),
                verb: EntityVerb::DeletePermanently,
                route,
                options: JobOptions::default(),
            },
            handle,
            &mut tx,
        ));
        drop(tx);
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    fn finished(events: &[JobEvent]) -> &JobFinish {
        match events.last() {
            Some(JobEvent::Finished(finish)) => finish,
            other => panic!("expected Finished, got {other:?}"),
        }
    }

    fn deleted() -> JobResult {
        JobResult::Deleted(DeleteReport {
            items: 3,
            bytes: 9,
            failures: Vec::new(),
        })
    }

    #[test]
    fn the_agent_route_polls_until_the_job_finishes() {
        let api = Arc::new(FakeApi::default());
        *api.act_reply.lock().unwrap() = Some(Ok(view(JobState::Running)));
        api.job_replies.lock().unwrap().extend([
            Ok(view(JobState::Running)),
            Ok(view(JobState::Succeeded(deleted()))),
        ]);
        let route = Route::Agent;
        let events = drive(
            &runner(api.clone(), None),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        assert_eq!(finished(&events).result, Ok(deleted()));
        assert_eq!(api.calls(), ["act", "job", "job"]);
    }

    #[test]
    fn a_running_job_survives_one_failed_read_and_loses_the_connection_on_the_second() {
        let api = Arc::new(FakeApi::default());
        *api.act_reply.lock().unwrap() = Some(Ok(view(JobState::Running)));
        api.job_replies.lock().unwrap().extend([
            Err(Failure::NotConnected),
            Ok(view(JobState::Succeeded(JobResult::Done))),
        ]);
        let route = Route::Agent;
        let events = drive(
            &runner(api.clone(), None),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        assert_eq!(finished(&events).result, Ok(JobResult::Done));

        let api = Arc::new(FakeApi::default());
        *api.act_reply.lock().unwrap() = Some(Ok(view(JobState::Running)));
        api.job_replies
            .lock()
            .unwrap()
            .extend([Err(Failure::NotConnected), Err(Failure::NotConnected)]);
        let events = drive(
            &runner(api.clone(), None),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        let error = finished(&events).result.clone().unwrap_err();
        assert!(error.connection_lost);
        assert_eq!(api.calls(), ["act", "job", "job"]);
    }

    #[test]
    fn a_service_without_the_pillar_asks_for_an_update() {
        let api = Arc::new(FakeApi::default());
        *api.act_reply.lock().unwrap() = Some(Err(Failure::unsupported("actions")));
        let route = Route::Agent;
        let events = drive(
            &runner(api, None),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        let error = finished(&events).result.clone().unwrap_err();
        assert_eq!(error.message, crate::entity::messages::UPDATE_SERVICE);
    }

    #[test]
    fn a_failed_job_keeps_the_services_failure() {
        let api = Arc::new(FakeApi::default());
        let mut failure =
            ActionFailure::new(ActionErrorCode::DependentsRunning, "Others depend on it.");
        failure.dependents = vec!["B".into()];
        *api.act_reply.lock().unwrap() = Some(Ok(view(JobState::Failed(failure))));
        let route = Route::Agent;
        let events = drive(
            &runner(api, None),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        let error = finished(&events).result.clone().unwrap_err();
        assert_eq!(error.code, ActionErrorCode::DependentsRunning);
        assert_eq!(error.dependents, ["B"]);
    }

    #[test]
    fn the_helper_route_announces_the_prompt_then_follows_the_minted_token() {
        let api = Arc::new(FakeApi::default());
        api.watched_replies.lock().unwrap().extend([
            Ok(None),
            Ok(Some(view(JobState::Running))),
            Ok(Some(view(JobState::Succeeded(deleted())))),
        ]);
        let elevator = Arc::new(FakeElevator::approving());
        let route = Route::ElevatedHelper;
        let events = drive(
            &runner(api.clone(), Some(elevator.clone())),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        assert_eq!(events[0], JobEvent::AwaitingApproval);
        assert_eq!(finished(&events).result, Ok(deleted()));
        assert_eq!(*elevator.calls.lock().unwrap(), 1);
        assert_eq!(api.calls(), ["watched", "watched", "watched"]);
    }

    #[test]
    fn a_cancelled_prompt_sends_nothing_to_the_service() {
        let api = Arc::new(FakeApi::default());
        let elevator = Arc::new(FakeElevator::failing(ElevatedActionError::Cancelled));
        let route = Route::ElevatedHelper;
        let events = drive(
            &runner(api.clone(), Some(elevator)),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        assert_eq!(events[0], JobEvent::AwaitingApproval);
        let error = finished(&events).result.clone().unwrap_err();
        assert_eq!(error.approval, Some(ApprovalOutcome::Cancelled));
        assert!(api.calls().is_empty());
    }

    #[test]
    fn an_unknown_watched_job_past_the_grace_period_was_never_received() {
        let api = Arc::new(FakeApi::default());
        let elevator = Arc::new(FakeElevator::approving());
        let route = Route::ElevatedHelper;
        let events = drive(
            &runner(api, Some(elevator)),
            route.clone(),
            JobRunner::handle_for(&route),
        );
        let error = finished(&events).result.clone().unwrap_err();
        assert_eq!(error.message, crate::entity::messages::NOT_RECEIVED);
    }

    #[test]
    fn cancelling_a_running_watched_job_sends_one_cancel() {
        let api = Arc::new(FakeApi::default());
        {
            let mut replies = api.watched_replies.lock().unwrap();
            replies.extend((0..8).map(|_| Ok(Some(view(JobState::Running)))));
            replies.push_back(Ok(Some(JobView {
                deleted_items: Some(12),
                ..view(JobState::Cancelled)
            })));
        }
        let elevator = Arc::new(FakeElevator::approving());
        let route = Route::ElevatedHelper;
        let handle = JobRunner::handle_for(&route);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (mut tx, mut rx) = mpsc::channel(64);
        let job_runner = runner(api.clone(), Some(elevator));
        let request = JobRequest {
            target: delete_target(),
            verb: EntityVerb::DeletePermanently,
            route,
            options: JobOptions::default(),
        };
        rt.block_on(async {
            let cancelling = {
                let handle = handle.clone();
                let api = api.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                    handle.cancel(&*api).await;
                    handle.cancel(&*api).await;
                }
            };
            tokio::join!(job_runner.run(request, handle.clone(), &mut tx), cancelling);
        });
        drop(tx);
        let mut last = None;
        while let Ok(event) = rx.try_recv() {
            last = Some(event);
        }
        let Some(JobEvent::Finished(done)) = last else {
            panic!("finished");
        };
        let error = done.result.clone().unwrap_err();
        assert!(error.cancelled);
        assert_eq!(error.message, ActionError::cancelled(Some(12)).message);
        assert_eq!(
            api.calls()
                .iter()
                .filter(|c| *c == "cancel_watched")
                .count(),
            1
        );
    }

    #[test]
    fn the_local_route_runs_on_this_computer() {
        let root = std::env::temp_dir().join(format!("uplink-entity-job-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"x").unwrap();
        let api = Arc::new(FakeApi::default());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (mut tx, mut rx) = mpsc::channel(64);
        let route = Route::Local;
        rt.block_on(runner(api.clone(), None).run(
            JobRequest {
                target: EntityTarget::from_paths([root.to_str().unwrap()]).unwrap(),
                verb: EntityVerb::DeletePermanently,
                route: route.clone(),
                options: JobOptions::default(),
            },
            JobRunner::handle_for(&route),
            &mut tx,
        ));
        drop(tx);
        let mut last = None;
        while let Ok(event) = rx.try_recv() {
            last = Some(event);
        }
        let Some(JobEvent::Finished(done)) = last else {
            panic!("finished");
        };
        assert!(matches!(done.result, Ok(JobResult::Deleted(_))));
        assert!(!root.exists());
        assert!(api.calls().is_empty());
    }
}
