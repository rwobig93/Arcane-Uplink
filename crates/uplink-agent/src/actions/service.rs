//! [`ActionsService`]: the `actions` pillar over IPC.
//!
//! Every `Act` request, in order: the tier is re-checked from the peer's own
//! token; a watch token must be well formed and unused; the executor must
//! support the action; limits and the safety policy must pass; the
//! registry must admit the job (`Busy` otherwise). A refusal after a
//! successful decode is stored as a finished `Failed` job, so the submitter
//! (or the holder of its watch token) reads the reason the same way it reads
//! a result. An admitted job is spawned at once, so a caller that disconnects
//! cannot strand it; it is audited at start (`Change` only) and end,
//! reported as an event at end, and the reply waits briefly so quick actions
//! come back finished.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uplink_core::tier::PermissionTier;
use uplink_proto::actions::{
    ActClass, ActCommand, ActRequest, ActionErrorCode, ActionFailure, Command, ConfigureCommand,
    JobId, JobResult, JobState, JobView, ReadCommand, Response, WatchToken,
};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::pillar::NoTopic;

use super::audit::{
    AccountNames, ActionAudit, AuditRecord, CallerFacts, PeerImages, SystemAccountNames,
    SystemPeerImages,
};
use super::executor::{CallerIdentity, EntityExecutor, ExecRequest, ProgressSink};
use super::jobs::{JobRegistry, TokenHash, NOT_YOURS};
use super::policy::{ActionPolicy, TargetGuard};
use crate::authz::{AuthzDecision, ConsentGate, TierGate};
use crate::dispatch::{PillarService, RequestContext};
use crate::events::adapters_actions::EntityActionEvents;
use crate::events::EventSink;

/// How long the first reply waits for a job to finish.
pub const FIRST_REPLY_WAIT: Duration = Duration::from_secs(2);

const TOKEN_USED: &str =
    "That request was already used. Start the action again from Arcane Uplink.";
const TOKEN_MALFORMED: &str = "The request was not understood. Start the action again.";

struct Inner {
    executor: Arc<dyn EntityExecutor>,
    policy: ActionPolicy,
    registry: Arc<JobRegistry>,
    audit: Arc<dyn ActionAudit>,
    events: Option<EventSink>,
    names: Arc<dyn AccountNames>,
    images: Arc<dyn PeerImages>,
    shutdown: CancellationToken,
    first_reply_wait: Duration,
}

/// Stops every running job when the agent stops.
#[derive(Clone)]
pub struct ActionsHandle {
    registry: Arc<JobRegistry>,
    shutdown: CancellationToken,
}

impl ActionsHandle {
    /// Cancels every running job and waits up to `limit` for each to end and
    /// be audited as cancelled.
    pub async fn shutdown(&self, limit: Duration) {
        self.shutdown.cancel();
        if !self.registry.wait_idle(limit).await {
            tracing::warn!(
                running = self.registry.running_count(),
                "entity actions still running at shutdown"
            );
        }
    }
}

pub struct ActionsService {
    inner: Arc<Inner>,
}

impl ActionsService {
    pub fn new(
        executor: Arc<dyn EntityExecutor>,
        policy: ActionPolicy,
        audit: Arc<dyn ActionAudit>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                executor,
                policy,
                registry: Arc::new(JobRegistry::new()),
                audit,
                events: None,
                names: Arc::new(SystemAccountNames),
                images: Arc::new(SystemPeerImages::new()),
                shutdown: CancellationToken::new(),
                first_reply_wait: FIRST_REPLY_WAIT,
            }),
        }
    }

    fn update(mut self, change: impl FnOnce(&mut Inner)) -> Self {
        change(Arc::get_mut(&mut self.inner).expect("configured before use"));
        self
    }

    /// Reports each finished job as an `entity_action` event.
    pub fn with_events(self, events: EventSink) -> Self {
        self.update(|inner| inner.events = Some(events))
    }

    pub fn with_identity(self, names: Arc<dyn AccountNames>, images: Arc<dyn PeerImages>) -> Self {
        self.update(|inner| {
            inner.names = names;
            inner.images = images;
        })
    }

    pub fn with_first_reply_wait(self, wait: Duration) -> Self {
        self.update(|inner| inner.first_reply_wait = wait)
    }

    pub fn shutdown_handle(&self) -> ActionsHandle {
        ActionsHandle {
            registry: Arc::clone(&self.inner.registry),
            shutdown: self.inner.shutdown.clone(),
        }
    }

    fn not_yours() -> RemoteError {
        RemoteError::new(ErrorCode::BadRequest, NOT_YOURS)
    }

    fn read(&self, command: ReadCommand, owner: &str) -> Result<Response, RemoteError> {
        let registry = &self.inner.registry;
        match command {
            ReadCommand::Capabilities => {
                Ok(Response::Capabilities(self.inner.executor.capabilities()))
            }
            ReadCommand::Job { id } => registry
                .get(owner, &id)
                .map(Response::Job)
                .ok_or_else(Self::not_yours),
            ReadCommand::WatchedJob { token } => Ok(Response::WatchedJob(
                token
                    .is_well_formed()
                    .then(|| registry.get_watched(TokenHash::of(&token)))
                    .flatten(),
            )),
        }
    }

    fn configure(
        &self,
        command: ConfigureCommand,
        ctx: &RequestContext,
        owner: &str,
    ) -> Result<Response, RemoteError> {
        if let AuthzDecision::Deny { reason } = ConsentGate::check_command(&ctx.peer, &command) {
            return Err(RemoteError::new(ErrorCode::PermissionDenied, reason));
        }
        let registry = &self.inner.registry;
        match command {
            ConfigureCommand::CancelJob { id } => {
                if registry.cancel(owner, &id) {
                    Ok(Response::Ack)
                } else {
                    Err(Self::not_yours())
                }
            }
            ConfigureCommand::CancelWatchedJob { token } => {
                if token.is_well_formed() {
                    registry.cancel_watched(TokenHash::of(&token));
                }
                Ok(Response::Ack)
            }
        }
    }

    async fn act(
        &self,
        request: ActRequest,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        if let AuthzDecision::Deny { reason } = TierGate::check(&ctx.peer, PermissionTier::Act) {
            return Err(RemoteError::new(ErrorCode::PermissionDenied, reason));
        }
        let ActRequest {
            command,
            watch,
            origin,
        } = request;
        let watch = match watch {
            Some(token) => Some(self.claim(&token)?),
            None => None,
        };
        let identity = CallerIdentity::of(&ctx.peer);
        let owner_account = identity.account.clone();
        let owner = identity.owner_key();
        let names = Arc::clone(&self.inner.names);
        let images = Arc::clone(&self.inner.images);
        let caller = tokio::task::spawn_blocking(move || {
            CallerFacts::resolve(identity, origin, names.as_ref(), images.as_ref())
        })
        .await
        .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))?;

        let now = uplink_core::time::now_unix_ms();
        let class = command.class();
        let refuse = |failure: ActionFailure| {
            tracing::info!(
                peer = %ctx.peer,
                kind = ?command.kind(),
                code = ?failure.code,
                "entity action refused"
            );
            Ok(Response::Job(self.inner.registry.record_refusal(
                &owner,
                command.kind(),
                class,
                watch,
                failure,
                now,
            )))
        };
        if let Some(reason) = self
            .inner
            .executor
            .capabilities()
            .for_command(&command)
            .reason()
        {
            return refuse(ActionFailure::new(ActionErrorCode::Unsupported, reason));
        }
        let policy = self.inner.policy.for_account(&owner_account);
        if let Err(failure) = policy.check_request(&command) {
            return refuse(failure);
        }
        let started = match self.inner.registry.start(
            &owner,
            command.kind(),
            class,
            watch,
            &self.inner.shutdown,
            now,
        ) {
            Ok(started) => started,
            Err(failure) => return refuse(failure),
        };
        tracing::info!(peer = %ctx.peer, kind = ?command.kind(), job = %started.id, "entity action started");
        let id = started.id.clone();
        let mut finished = started.finished.clone();
        // No await between admission and this spawn: a dropped handler would
        // otherwise leave the job running forever.
        tokio::spawn(Arc::clone(&self.inner).run_job(
            command,
            caller,
            started.id,
            started.started_at_ms,
            started.cancel,
        ));
        let _ = tokio::time::timeout(self.inner.first_reply_wait, finished.wait_for(|done| *done))
            .await;
        self.inner
            .registry
            .get(&owner, &id)
            .map(Response::Job)
            .ok_or_else(Self::not_yours)
    }

    fn claim(&self, token: &WatchToken) -> Result<TokenHash, RemoteError> {
        if !token.is_well_formed() {
            return Err(RemoteError::new(ErrorCode::BadRequest, TOKEN_MALFORMED));
        }
        let hash = TokenHash::of(token);
        if !self.inner.registry.claim_token(hash) {
            tracing::warn!("an Act request reused a watch token");
            return Err(RemoteError::new(ErrorCode::BadRequest, TOKEN_USED));
        }
        Ok(hash)
    }
}

impl Inner {
    async fn run_job(
        self: Arc<Self>,
        command: ActCommand,
        caller: CallerFacts,
        id: JobId,
        started_at_ms: i64,
        cancel: CancellationToken,
    ) {
        if command.class() == ActClass::Change {
            let running = JobView {
                id: id.clone(),
                kind: command.kind(),
                state: JobState::Running,
                progress: None,
                started_at_ms,
                finished_at_ms: None,
                deleted_items: None,
            };
            self.audit
                .record(AuditRecord::of(&command, &caller, &running, started_at_ms))
                .await;
        }
        let registry = Arc::clone(&self.registry);
        let progress_id = id.clone();
        let progress = ProgressSink::new(move |progress| registry.progress(&progress_id, progress));
        let request = ExecRequest {
            command: command.clone(),
            caller: caller.identity.clone(),
            guard: TargetGuard::new(
                self.policy.for_account(&caller.identity.account),
                command.acknowledged_warning(),
            ),
        };
        let executor = Arc::clone(&self.executor);
        let job_cancel = cancel.clone();
        // Its own task, so a panicking executor still ends the job and frees
        // the caller's slot.
        let outcome =
            tokio::spawn(async move { executor.run(request, progress, job_cancel).await }).await;
        let deleted = match &outcome {
            Ok(Ok(JobResult::Deleted(report))) => Some(report.items),
            _ => None,
        };
        let state = if cancel.is_cancelled() {
            JobState::Cancelled
        } else {
            match outcome {
                Ok(Ok(result)) => JobState::Succeeded(result),
                Ok(Err(failure)) => JobState::Failed(failure),
                Err(err) => {
                    tracing::error!(%err, job = %id, "entity action executor failed");
                    JobState::Failed(ActionFailure::new(
                        ActionErrorCode::Internal,
                        "Arcane Uplink could not finish this. Try again.",
                    ))
                }
            }
        };
        let now = uplink_core::time::now_unix_ms();
        let Some(view) = self.registry.finish(&id, state, deleted, now) else {
            return;
        };
        tracing::info!(job = %id, kind = ?view.kind, outcome = crate::actions::audit::outcome_label(&view.state), "entity action finished");
        self.audit
            .record(AuditRecord::of(&command, &caller, &view, now))
            .await;
        if let Some(events) = &self.events {
            events.try_emit(EntityActionEvents::draft(&command, &caller, &view));
        }
    }
}

#[async_trait]
impl PillarService for ActionsService {
    type Command = Command;
    type Topic = NoTopic;

    async fn handle(
        &self,
        command: Command,
        ctx: &RequestContext,
    ) -> Result<Response, RemoteError> {
        let owner = CallerIdentity::of(&ctx.peer).owner_key();
        match command {
            Command::Read(read) => self.read(read, &owner),
            Command::Configure(configure) => self.configure(configure, ctx, &owner),
            Command::Act(request) => self.act(request, ctx).await,
        }
    }

    async fn subscribe(
        &self,
        topic: NoTopic,
        _ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<NoTopic>, RemoteError> {
        match topic {}
    }
}
