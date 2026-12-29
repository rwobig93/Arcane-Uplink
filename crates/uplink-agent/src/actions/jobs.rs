//! [`JobRegistry`]: the running and recently finished entity-action jobs,
//! their owners, limits and watch-token bindings.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uplink_proto::actions::{
    ActClass, ActionErrorCode, ActionFailure, JobId, JobKind, JobProgress, JobState, JobView,
    WatchToken,
};
use uplink_proto::query::UnixMs;

/// Most jobs running at once on the machine.
pub const MAX_RUNNING_JOBS: usize = 4;
/// Most running `Change` jobs per caller account.
pub const MAX_RUNNING_CHANGES_PER_CALLER: usize = 1;
/// How long a finished job (and its watch binding) stays readable.
pub const FINISHED_JOB_TTL: Duration = Duration::from_secs(10 * 60);
/// Watch tokens remembered as used, oldest forgotten first.
const MAX_SEEN_TOKENS: usize = 65_536;

/// The one answer for an unknown, expired or foreign job id, so a caller
/// cannot learn whether someone else's job exists.
pub const NOT_YOURS: &str = "That action has finished or is not yours.";

/// sha256 of a watch token. Only the hash is stored, and jobs are looked up
/// by it, so no comparison of the raw token is timing-sensitive.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub fn of(token: &WatchToken) -> Self {
        let mut hash = [0u8; 32];
        hash.copy_from_slice(Sha256::digest(token.expose().as_bytes()).as_slice());
        Self(hash)
    }
}

impl std::fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TokenHash({:02x}{:02x}..)", self.0[0], self.0[1])
    }
}

/// A job that was admitted and must now be run.
#[derive(Debug)]
pub struct StartedJob {
    pub id: JobId,
    pub cancel: CancellationToken,
    pub finished: watch::Receiver<bool>,
    pub started_at_ms: UnixMs,
}

#[derive(Debug)]
struct Job {
    view: JobView,
    owner: String,
    class: ActClass,
    cancel: CancellationToken,
    watch: Option<TokenHash>,
    finished_at: Option<Instant>,
    finished: watch::Sender<bool>,
}

#[derive(Debug, Default)]
struct Inner {
    jobs: HashMap<JobId, Job>,
    by_watch: HashMap<TokenHash, JobId>,
    seen_tokens: HashSet<TokenHash>,
    seen_order: VecDeque<TokenHash>,
}

impl Inner {
    fn prune(&mut self, now: Instant) {
        let expired: Vec<JobId> = self
            .jobs
            .iter()
            .filter(|(_, job)| {
                job.finished_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= FINISHED_JOB_TTL)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(job) = self.jobs.remove(&id) {
                if let Some(hash) = job.watch {
                    self.by_watch.remove(&hash);
                }
            }
        }
    }

    fn running(&self) -> impl Iterator<Item = &Job> {
        self.jobs.values().filter(|job| job.finished_at.is_none())
    }
}

/// Jobs keyed by random id, owned by the caller account that submitted them.
#[derive(Debug, Default)]
pub struct JobRegistry {
    inner: Mutex<Inner>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `hash` as used. `false` when a request already carried it: a
    /// token binds at most one job, ever, which makes an approved UAC helper
    /// request single use.
    pub fn claim_token(&self, hash: TokenHash) -> bool {
        let mut inner = self.inner.lock();
        if !inner.seen_tokens.insert(hash) {
            return false;
        }
        inner.seen_order.push_back(hash);
        if inner.seen_order.len() > MAX_SEEN_TOKENS {
            if let Some(oldest) = inner.seen_order.pop_front() {
                inner.seen_tokens.remove(&oldest);
            }
        }
        true
    }

    /// Admits a job for `owner` or fails `Busy`.
    pub fn start(
        &self,
        owner: &str,
        kind: JobKind,
        class: ActClass,
        watch: Option<TokenHash>,
        parent: &CancellationToken,
        now_ms: UnixMs,
    ) -> Result<StartedJob, ActionFailure> {
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        if inner.running().count() >= MAX_RUNNING_JOBS {
            return Err(ActionFailure::new(
                ActionErrorCode::Busy,
                "Arcane Uplink is already doing several things. Try again when they finish.",
            ));
        }
        if class == ActClass::Change
            && inner
                .running()
                .filter(|job| job.owner == owner && job.class == ActClass::Change)
                .count()
                >= MAX_RUNNING_CHANGES_PER_CALLER
        {
            return Err(ActionFailure::new(
                ActionErrorCode::Busy,
                "Another action of yours is still running. Try again when it finishes.",
            ));
        }
        let id = JobId::generate();
        let cancel = parent.child_token();
        let (finished, finished_rx) = watch::channel(false);
        if let Some(hash) = watch {
            inner.by_watch.insert(hash, id.clone());
        }
        inner.jobs.insert(
            id.clone(),
            Job {
                view: JobView {
                    id: id.clone(),
                    kind,
                    state: JobState::Running,
                    progress: None,
                    started_at_ms: now_ms,
                    finished_at_ms: None,
                    deleted_items: None,
                },
                owner: owner.to_string(),
                class,
                cancel: cancel.clone(),
                watch,
                finished_at: None,
                finished,
            },
        );
        Ok(StartedJob {
            id,
            cancel,
            finished: finished_rx,
            started_at_ms: now_ms,
        })
    }

    /// Stores a request refused before it ran as a finished `Failed` job, so
    /// the submitter (or the holder of its watch token) can read the reason.
    pub fn record_refusal(
        &self,
        owner: &str,
        kind: JobKind,
        class: ActClass,
        watch: Option<TokenHash>,
        failure: ActionFailure,
        now_ms: UnixMs,
    ) -> JobView {
        let id = JobId::generate();
        let view = JobView {
            id: id.clone(),
            kind,
            state: JobState::Failed(failure),
            progress: None,
            started_at_ms: now_ms,
            finished_at_ms: Some(now_ms),
            deleted_items: None,
        };
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        if let Some(hash) = watch {
            inner.by_watch.insert(hash, id.clone());
        }
        let (finished, _) = watch::channel(true);
        inner.jobs.insert(
            id,
            Job {
                view: view.clone(),
                owner: owner.to_string(),
                class,
                cancel: CancellationToken::new(),
                watch,
                finished_at: Some(Instant::now()),
                finished,
            },
        );
        view
    }

    pub fn progress(&self, id: &JobId, progress: JobProgress) {
        if let Some(job) = self.inner.lock().jobs.get_mut(id) {
            if job.finished_at.is_none() {
                job.view.progress = Some(progress);
            }
        }
    }

    /// Ends a running job. `None` when it was already finished or is gone.
    /// `deleted` is what the executor counted in the end; a cancelled delete
    /// without it keeps the count of its last progress report.
    pub fn finish(
        &self,
        id: &JobId,
        state: JobState,
        deleted: Option<u64>,
        now_ms: UnixMs,
    ) -> Option<JobView> {
        let mut inner = self.inner.lock();
        let job = inner.jobs.get_mut(id)?;
        if job.finished_at.is_some() {
            return None;
        }
        if state == JobState::Cancelled
            && matches!(job.view.kind, JobKind::DeletePaths | JobKind::ForceDelete)
        {
            let reported = job.view.progress.as_ref().map(|step| step.items_done);
            job.view.deleted_items = deleted.or(reported).or(Some(0));
        }
        job.view.state = state;
        job.view.finished_at_ms = Some(now_ms);
        job.finished_at = Some(Instant::now());
        job.finished.send_replace(true);
        Some(job.view.clone())
    }

    /// The caller's own job.
    pub fn get(&self, owner: &str, id: &JobId) -> Option<JobView> {
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        inner
            .jobs
            .get(id)
            .filter(|job| job.owner == owner)
            .map(|job| job.view.clone())
    }

    /// The job bound to a watch token, whoever submitted it.
    pub fn get_watched(&self, hash: TokenHash) -> Option<JobView> {
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        let id = inner.by_watch.get(&hash)?.clone();
        inner.jobs.get(&id).map(|job| job.view.clone())
    }

    /// Cancels the caller's own job; `false` when it is unknown or foreign.
    pub fn cancel(&self, owner: &str, id: &JobId) -> bool {
        let mut inner = self.inner.lock();
        inner.prune(Instant::now());
        match inner.jobs.get(id).filter(|job| job.owner == owner) {
            Some(job) => {
                job.cancel.cancel();
                true
            }
            None => false,
        }
    }

    pub fn cancel_watched(&self, hash: TokenHash) {
        let inner = self.inner.lock();
        if let Some(job) = inner.by_watch.get(&hash).and_then(|id| inner.jobs.get(id)) {
            job.cancel.cancel();
        }
    }

    pub fn cancel_all(&self) {
        for job in self.inner.lock().running() {
            job.cancel.cancel();
        }
    }

    pub fn running_count(&self) -> usize {
        self.inner.lock().running().count()
    }

    /// Waits until no job is running, polling because jobs finish on their
    /// own tasks.
    pub async fn wait_idle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while self.running_count() > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(
        registry: &JobRegistry,
        owner: &str,
        class: ActClass,
    ) -> Result<StartedJob, ActionFailure> {
        registry.start(
            owner,
            JobKind::DeletePaths,
            class,
            None,
            &CancellationToken::new(),
            1,
        )
    }

    #[test]
    fn running_limits_are_machine_wide_and_per_caller() {
        let registry = JobRegistry::new();
        start(&registry, "a", ActClass::Change).unwrap();
        assert_eq!(
            start(&registry, "a", ActClass::Change).unwrap_err().code,
            ActionErrorCode::Busy
        );
        start(&registry, "a", ActClass::Inspect).unwrap();
        start(&registry, "b", ActClass::Change).unwrap();
        start(&registry, "c", ActClass::Inspect).unwrap();
        assert_eq!(
            start(&registry, "d", ActClass::Inspect).unwrap_err().code,
            ActionErrorCode::Busy
        );
    }

    #[test]
    fn foreign_and_unknown_ids_look_the_same() {
        let registry = JobRegistry::new();
        let job = start(&registry, "a", ActClass::Inspect).unwrap();
        assert!(registry.get("a", &job.id).is_some());
        assert_eq!(registry.get("b", &job.id), None);
        assert_eq!(registry.get("a", &JobId::generate()), None);
        assert!(!registry.cancel("b", &job.id));
        assert!(!job.cancel.is_cancelled());
        assert!(registry.cancel("a", &job.id));
        assert!(job.cancel.is_cancelled());
    }

    #[test]
    fn a_token_binds_once_and_only_its_hash_is_kept() {
        let registry = JobRegistry::new();
        let token = WatchToken::generate();
        let hash = TokenHash::of(&token);
        assert!(registry.claim_token(hash));
        assert!(!registry.claim_token(hash));
        let job = registry
            .start(
                "a",
                JobKind::DeletePaths,
                ActClass::Change,
                Some(hash),
                &CancellationToken::new(),
                1,
            )
            .unwrap();
        assert_eq!(registry.get_watched(hash).unwrap().id, job.id);
        assert_eq!(
            registry.get_watched(TokenHash::of(&WatchToken::generate())),
            None
        );
        let debug = format!("{registry:?}");
        assert!(!debug.contains(token.expose()));
        registry.cancel_watched(hash);
        assert!(job.cancel.is_cancelled());
    }

    #[tokio::test(start_paused = true)]
    async fn finished_jobs_expire_with_their_binding() {
        let registry = JobRegistry::new();
        let hash = TokenHash::of(&WatchToken::generate());
        let job = registry
            .start(
                "a",
                JobKind::MeasureTree,
                ActClass::Inspect,
                Some(hash),
                &CancellationToken::new(),
                1,
            )
            .unwrap();
        let finish = |now| registry.finish(&job.id, JobState::Cancelled, None, now);
        assert!(finish(2).is_some());
        assert!(finish(3).is_none());
        assert!(*job.finished.borrow());
        tokio::time::advance(FINISHED_JOB_TTL - Duration::from_secs(1)).await;
        assert!(registry.get_watched(hash).is_some());
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(registry.get_watched(hash), None);
        assert_eq!(registry.get("a", &job.id), None);
    }
}
