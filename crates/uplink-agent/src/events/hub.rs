//! [`EventsHub`]: turns [`EventDraft`]s into recorded events and owns the
//! machine-wide event settings.
//!
//! Settings saved on the older three-level criticality scale are upgraded
//! as they decode (see [`EventSettings`]); the stored copy is rewritten on
//! the next save.
//!
//! Per draft: the kind's effective setting decides whether it is dropped
//! (disabled kinds never reach the store) and its criticality, and a draft
//! an exclusion of its kind matches (a pattern against its path subject, or
//! the key of an entry without one) is recorded at `Log` or, in
//! [`ExcludedMode::Ignore`], dropped the same way. Exclusions are
//! compiled when settings load or change, never per draft; repeats of a
//! `dedup_key` inside the dedup window are dropped atomically with the
//! insert; the stored record is published on `Topic::Stream` and routed by
//! criticality ([`EventRouter`]).
//!
//! A batch the store refuses is queued for writing and streamed and routed
//! at once with negative ids (stored ids are positive). While queued, a
//! draft repeating the `dedup_key` of a queued row inside the dedup window
//! is dropped before it streams, as the store would drop it; a repeat of a
//! row the store already holds still streams once and is dropped when the
//! queue is written. The queue is retried with backoff ahead of any newer
//! batch, so rows are stored in arrival order and a queued record is never
//! streamed again once stored. Only when the queue is empty is every user
//! sent `ReadStateChanged`, so the app's reload from the store never hides
//! rows still waiting. Past [`PENDING_CAPACITY`] the oldest queued rows are
//! dropped and counted.
//!
//! Ordering: rows are stored, and records are published on
//! `Topic::Stream`, in the order their drafts were drained. Routing runs on
//! per-kind lanes ([`route_lanes`]): records of one kind are routed in that
//! same order, kinds do not wait on each other, and the drain loop waits on
//! routing only while a kind's lane is full, so a slow route does not stall
//! storing and streaming. [`EventsHub::record`] and
//! [`EventsHub::record_batch`] return once their records are routed; the
//! drain loop does not wait, and on shutdown waits for every lane to empty.
//!
//! Unread counts are per user, so the hub never publishes a count. It bumps
//! a generation counter whenever any user's count may have changed (an
//! unread-tracking append, or a mark command) and each `Topic::UnreadCount`
//! subscription recomputes its own user's count from that.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::sync::{broadcast, mpsc, watch, Mutex as AsyncMutex};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uplink_collectors::error::PersistError;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::events::{
    Criticality, EventField, EventKind, EventListQuery, EventRecord, EventSettings, ExcludedMode,
    ExclusionKey, ExclusionMatcher, SourceRef, SystemFileWatch, PILLAR,
};
use uplink_store::repos::events::{EventCriticality, EventFilter, EventRow, EventsRepo, NewEvent};
use uplink_store::{StoreError, TimeRange};

mod route_lanes;

use self::route_lanes::RouteLanes;
use super::names::EventNames;
use super::routing::{BuiltinAlerts, EventRouter};
use super::sink::{DropLog, EventDraft};
use super::throughput::ThroughputWatchFeed;
use super::UserKey;

/// Settings key name; the full key is `events.settings`.
pub const SETTINGS_NAME: &str = "settings";

/// Repeats of a `dedup_key` within this long are dropped.
pub const DEFAULT_DEDUP_WINDOW: Duration = Duration::from_secs(10 * 60);

const STREAM_BUFFER: usize = 64;
const DRAIN_BATCH: usize = 64;
/// Skipped exclusions logged one by one for a settings value.
const SKIPPED_EXCLUSIONS_LOGGED: usize = 10;
/// Wait before the first retry of a failed write; doubles up to
/// [`RETRY_MAX_DELAY`] while the store keeps failing.
const RETRY_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(30);
/// Most rows waiting for the store.
pub const PENDING_CAPACITY: usize = 1024;
/// Rows written per retry call.
const RETRY_CHUNK: usize = 256;
/// Minimum spacing of the queue-overflow log line.
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(60);

pub struct EventsHubDeps {
    pub repo: EventsRepo,
    pub settings: Arc<dyn SettingsStore>,
    pub alerts: Arc<dyn BuiltinAlerts>,
    pub dedup_window: Duration,
}

impl EventsHubDeps {
    /// Deps with the default dedup window.
    pub fn new(
        repo: EventsRepo,
        settings: Arc<dyn SettingsStore>,
        alerts: Arc<dyn BuiltinAlerts>,
    ) -> Self {
        Self {
            repo,
            settings,
            alerts,
            dedup_window: DEFAULT_DEDUP_WINDOW,
        }
    }
}

pub struct EventsHub {
    repo: EventsRepo,
    settings_store: Arc<dyn SettingsStore>,
    names: EventNames,
    settings: RwLock<ActiveSettings>,
    config_lock: AsyncMutex<()>,
    system_files: watch::Sender<SystemFileWatch>,
    throughput: ThroughputWatchFeed,
    routes: RouteLanes,
    dedup_window_ms: i64,
    stream: broadcast::Sender<EventRecord>,
    read_changes: broadcast::Sender<UserKey>,
    generation: watch::Sender<u64>,
    known_users: Mutex<HashSet<UserKey>>,
    store_dropped: AtomicU64,
    /// Serialises store writes so queued rows always precede newer ones.
    write_order: AsyncMutex<()>,
    pending: Mutex<PendingQueue>,
    pending_depth: AtomicUsize,
    unpersisted_ids: AtomicI64,
}

/// Whether recording waits for its records to be routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteWait {
    /// Return once every record is routed.
    Routed,
    /// Return once every record is queued on its lane.
    Queued,
}

/// What became of one row handed to [`EventsHub::persist`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Persisted {
    Stored(i64),
    Queued,
    /// A repeat inside the dedup window, of a stored or a queued row.
    Repeat,
}

/// Rows the store has not accepted yet, oldest first, and when to retry.
struct PendingQueue {
    rows: VecDeque<NewEvent>,
    /// Timestamps of the queued rows per `dedup_key`; holds only keys of
    /// queued rows, so it is bounded by [`PENDING_CAPACITY`].
    keys: HashMap<String, Vec<i64>>,
    dedup_window_ms: i64,
    delay: Duration,
    retry_at: Option<Instant>,
}

impl PendingQueue {
    fn new(dedup_window_ms: i64) -> Self {
        Self {
            rows: VecDeque::new(),
            keys: HashMap::new(),
            dedup_window_ms,
            delay: RETRY_INITIAL_DELAY,
            retry_at: None,
        }
    }

    /// Appends each of `rows` unless it repeats a queued row (or an earlier
    /// one of `rows`) the way the store's dedup would, then drops the oldest
    /// past [`PENDING_CAPACITY`]. Returns the outcome per row and how many
    /// were dropped for capacity.
    fn push(&mut self, rows: Vec<NewEvent>) -> (Vec<Persisted>, usize) {
        let mut outcomes = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(key) = &row.dedup_key {
                if self.repeats(key, row.ts_unix_ms) {
                    outcomes.push(Persisted::Repeat);
                    continue;
                }
                self.keys
                    .entry(key.clone())
                    .or_default()
                    .push(row.ts_unix_ms);
            }
            outcomes.push(Persisted::Queued);
            self.rows.push_back(row);
        }
        let excess = self.rows.len().saturating_sub(PENDING_CAPACITY);
        self.remove_oldest(excess);
        (outcomes, excess)
    }

    /// Mirrors the store: a queued row with `key` at or after
    /// `ts_unix_ms - window` makes this a repeat.
    fn repeats(&self, key: &str, ts_unix_ms: i64) -> bool {
        let window_ms = self.dedup_window_ms.max(0).unsigned_abs();
        self.keys.get(key).is_some_and(|stamps| {
            stamps
                .iter()
                .any(|&stamp| stamp.abs_diff(ts_unix_ms) <= window_ms)
        })
    }

    fn remove_oldest(&mut self, count: usize) {
        let count = count.min(self.rows.len());
        for row in self.rows.drain(..count) {
            let Some(key) = row.dedup_key else {
                continue;
            };
            if let Entry::Occupied(mut entry) = self.keys.entry(key) {
                let stamps = entry.get_mut();
                if let Some(index) = stamps.iter().position(|&stamp| stamp == row.ts_unix_ms) {
                    stamps.swap_remove(index);
                }
                if stamps.is_empty() {
                    entry.remove();
                }
            }
        }
    }

    fn due(&self, now: Instant) -> bool {
        self.retry_at.is_none_or(|at| at <= now)
    }

    fn failed(&mut self, now: Instant) {
        self.retry_at = Some(now + self.delay);
        self.delay = (self.delay * 2).min(RETRY_MAX_DELAY);
    }

    fn recovered(&mut self) {
        self.delay = RETRY_INITIAL_DELAY;
        self.retry_at = None;
    }
}

impl EventsHub {
    /// Loads the settings (defaults when none are stored).
    pub async fn load(deps: EventsHubDeps) -> Result<Arc<Self>, PersistError> {
        let settings: EventSettings = deps
            .settings
            .load_or_default(&settings_key(PILLAR, SETTINGS_NAME))
            .await?;
        let dedup_window_ms = i64::try_from(deps.dedup_window.as_millis()).unwrap_or(i64::MAX);
        Ok(Arc::new(Self {
            repo: deps.repo,
            names: EventNames::new(deps.settings.clone()),
            settings_store: deps.settings,
            system_files: watch::channel(settings.system_files.clone()).0,
            throughput: ThroughputWatchFeed::new(&settings),
            settings: RwLock::new(ActiveSettings::new(settings)),
            config_lock: AsyncMutex::new(()),
            routes: RouteLanes::new(EventRouter::new(deps.alerts)),
            dedup_window_ms,
            stream: broadcast::channel(STREAM_BUFFER).0,
            read_changes: broadcast::channel(STREAM_BUFFER).0,
            generation: watch::channel(0).0,
            known_users: Mutex::new(HashSet::new()),
            store_dropped: AtomicU64::new(0),
            write_order: AsyncMutex::new(()),
            pending: Mutex::new(PendingQueue::new(dedup_window_ms)),
            pending_depth: AtomicUsize::new(0),
            unpersisted_ids: AtomicI64::new(0),
        }))
    }

    /// Records drafts from `drafts` until every sink is dropped or
    /// `shutdown` fires. Queued drafts are taken in batches so a burst costs
    /// one store write, not one per draft; on shutdown what is still queued
    /// is written, and every recorded event routed, before this returns.
    pub async fn run(
        self: Arc<Self>,
        drafts: mpsc::Receiver<EventDraft>,
        shutdown: CancellationToken,
    ) {
        self.run_logging_drops(drafts, shutdown, None).await;
    }

    /// [`Self::run`] that also logs, at most once a minute, when the sink
    /// behind `queue_drops` ([`super::EventSink::drop_counter`]) has dropped
    /// more drafts because its queue was full.
    pub async fn run_logging_drops(
        self: Arc<Self>,
        mut drafts: mpsc::Receiver<EventDraft>,
        shutdown: CancellationToken,
        queue_drops: Option<Arc<AtomicU64>>,
    ) {
        let mut batch = Vec::with_capacity(DRAIN_BATCH);
        let mut drop_log = queue_drops.map(DropLog::new);
        let mut ticker = tokio::time::interval(DROP_LOG_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let retry_at = self.pending.lock().retry_at;
            tokio::select! {
                () = shutdown.cancelled() => {
                    self.drain_queued(&mut drafts, &mut batch).await;
                    self.retry_pending(true).await;
                    break;
                }
                () = Self::until(retry_at) => {
                    self.retry_pending(false).await;
                }
                _ = ticker.tick() => {
                    if let Some(log) = drop_log.as_mut() {
                        log.report();
                    }
                }
                received = drafts.recv_many(&mut batch, DRAIN_BATCH) => {
                    if received == 0 {
                        break;
                    }
                    self.record_drained(&mut batch, RouteWait::Queued).await;
                }
            }
        }
        self.routes.drain().await;
    }

    /// Sleeps until `at`; never wakes when there is nothing to wait for.
    async fn until(at: Option<Instant>) {
        match at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    }

    /// Writes every draft still queued, `DRAIN_BATCH` at a time.
    async fn drain_queued(
        &self,
        drafts: &mut mpsc::Receiver<EventDraft>,
        batch: &mut Vec<EventDraft>,
    ) {
        drafts.close();
        while let Ok(draft) = drafts.try_recv() {
            batch.push(draft);
            if batch.len() == DRAIN_BATCH {
                self.record_drained(batch, RouteWait::Queued).await;
            }
        }
        if !batch.is_empty() {
            self.record_drained(batch, RouteWait::Queued).await;
        }
    }

    /// Records one draft; `None` when disabled, a repeat, or not stored.
    pub async fn record(&self, draft: EventDraft) -> Option<EventRecord> {
        self.record_batch(vec![draft]).await.pop()
    }

    /// Records `drafts` in order and returns what was stored once it is
    /// routed.
    pub async fn record_batch(&self, mut drafts: Vec<EventDraft>) -> Vec<EventRecord> {
        self.record_drained(&mut drafts, RouteWait::Routed).await
    }

    /// [`Self::record_batch`] that empties `drafts` but keeps its capacity.
    /// A draft [`DraftFilter`] refuses is not kept, so turning an ignore
    /// option off, removing an exclusion or switching to
    /// [`ExcludedMode::Log`] later does not bring it back.
    async fn record_drained(
        &self,
        drafts: &mut Vec<EventDraft>,
        wait: RouteWait,
    ) -> Vec<EventRecord> {
        // Names are resolved first: a reachability target's address, which
        // its exclusions match, is only known once it is.
        let mut named = Vec::with_capacity(drafts.len());
        for draft in drafts.drain(..) {
            named.push(self.names.resolve(draft).await);
        }
        let accepted: Vec<(EventDraft, Criticality)> = {
            let active = self.settings.read();
            let filter = DraftFilter::new(&active.settings, &active.matcher);
            named
                .into_iter()
                .filter_map(|draft| {
                    let criticality = filter.admits(&draft)?;
                    Some((draft, criticality))
                })
                .collect()
        };
        if accepted.is_empty() {
            return Vec::new();
        }
        let rows: Vec<NewEvent> = accepted
            .iter()
            .map(|(draft, criticality)| EventCodec::new_event(draft, *criticality))
            .collect();
        let outcomes = self.persist(rows).await;

        let records: Vec<EventRecord> = accepted
            .into_iter()
            .zip(outcomes)
            .filter_map(|((draft, criticality), outcome)| {
                let id = match outcome {
                    Persisted::Stored(id) => id,
                    Persisted::Queued => self.unpersisted_ids.fetch_sub(1, Ordering::Relaxed) - 1,
                    Persisted::Repeat => return None,
                };
                Some(EventCodec::appended(id, draft, criticality))
            })
            .collect();
        if records
            .iter()
            .any(|record| record.id > 0 && record.criticality.tracks_read_state())
        {
            self.bump_generation();
        }
        let mut routing = Vec::new();
        for record in &records {
            let _ = self.stream.send(record.clone());
            let routed = self.routes.dispatch(record.clone()).await;
            if wait == RouteWait::Routed {
                routing.push(routed);
            }
        }
        for routed in routing {
            let _ = routed.await;
        }
        records
    }

    /// Writes `rows` behind anything already queued; one outcome per row.
    /// When the store does not take them they are queued instead.
    async fn persist(&self, rows: Vec<NewEvent>) -> Vec<Persisted> {
        let _order = self.write_order.lock().await;
        if self.has_pending() && !self.flush_pending(false).await {
            return self.enqueue(rows);
        }
        match self
            .repo
            .insert_many_deduped(rows.clone(), self.dedup_window_ms)
            .await
        {
            Ok(ids) => ids
                .into_iter()
                .map(|id| id.map_or(Persisted::Repeat, Persisted::Stored))
                .collect(),
            Err(err) => {
                tracing::warn!(%err, size = rows.len(), "failed to record events, queued for retry");
                self.pending.lock().failed(Instant::now());
                self.enqueue(rows)
            }
        }
    }

    fn has_pending(&self) -> bool {
        !self.pending.lock().rows.is_empty()
    }

    fn enqueue(&self, rows: Vec<NewEvent>) -> Vec<Persisted> {
        let mut pending = self.pending.lock();
        let (outcomes, dropped) = pending.push(rows);
        self.pending_depth
            .store(pending.rows.len(), Ordering::Relaxed);
        if dropped > 0 {
            self.store_dropped
                .fetch_add(dropped as u64, Ordering::Relaxed);
            tracing::warn!(dropped, "event retry queue full, oldest events dropped");
        }
        outcomes
    }

    /// Writes queued rows when the backoff has elapsed, or at once with
    /// `force`.
    pub(crate) async fn retry_pending(&self, force: bool) {
        let _order = self.write_order.lock().await;
        if self.has_pending() {
            self.flush_pending(force).await;
        }
    }

    /// `true` when nothing is left queued. The caller holds `write_order`.
    async fn flush_pending(&self, force: bool) -> bool {
        if !force && !self.pending.lock().due(Instant::now()) {
            return false;
        }
        let mut wrote = false;
        let emptied = loop {
            let chunk: Vec<NewEvent> = {
                let pending = self.pending.lock();
                pending.rows.iter().take(RETRY_CHUNK).cloned().collect()
            };
            if chunk.is_empty() {
                break true;
            }
            let size = chunk.len();
            match self
                .repo
                .insert_many_deduped(chunk, self.dedup_window_ms)
                .await
            {
                Ok(_) => {
                    let mut pending = self.pending.lock();
                    pending.remove_oldest(size);
                    self.pending_depth
                        .store(pending.rows.len(), Ordering::Relaxed);
                    wrote = true;
                }
                Err(err) => {
                    tracing::warn!(%err, size, "event retry failed");
                    self.pending.lock().failed(Instant::now());
                    break false;
                }
            }
        };
        if emptied {
            self.pending.lock().recovered();
            // A reload while rows are still queued would drop them from the
            // app's list, so rows stored by an earlier partial flush wait for
            // this announce too.
            if wrote {
                self.announce_stored();
            }
        }
        emptied
    }

    /// Every queued row is now stored: every user's subscription reloads,
    /// since the copies streamed earlier carried no stored id.
    fn announce_stored(&self) {
        self.bump_generation();
        let users: Vec<UserKey> = self.known_users.lock().iter().cloned().collect();
        for user in users {
            let _ = self.read_changes.send(user);
        }
    }

    /// Rows queued for the store after a failed write.
    pub fn pending_depth(&self) -> usize {
        self.pending_depth.load(Ordering::Relaxed)
    }

    /// Queued events dropped because the retry queue was full.
    pub fn store_dropped(&self) -> u64 {
        self.store_dropped.load(Ordering::Relaxed)
    }

    pub fn settings(&self) -> EventSettings {
        self.settings.read().settings.clone()
    }

    /// The compiled exclusions in force; replaced only when the settings are.
    #[cfg(test)]
    fn exclusion_matcher(&self) -> Arc<ExclusionMatcher> {
        self.settings.read().matcher.clone()
    }

    /// Validates, persists and applies machine-wide settings; invalid input
    /// is refused, never adjusted.
    pub async fn set_settings(
        &self,
        settings: EventSettings,
    ) -> Result<EventSettings, RemoteError> {
        settings
            .validate()
            .map_err(|err| RemoteError::new(ErrorCode::BadRequest, err.to_string()))?;
        let _guard = self.config_lock.lock().await;
        settings
            .check_added_exclusions(&self.settings.read().settings)
            .map_err(|err| RemoteError::new(ErrorCode::BadRequest, err.to_string()))?;
        // Compiled before the save, so settings that cannot be compiled are
        // never what the next start loads.
        let active = ActiveSettings::new(settings.clone());
        self.settings_store
            .save_typed(&settings_key(PILLAR, SETTINGS_NAME), &settings)
            .await?;
        *self.settings.write() = active;
        self.system_files.send_if_modified(|current| {
            let changed = *current != settings.system_files;
            if changed {
                *current = settings.system_files.clone();
            }
            changed
        });
        self.throughput.apply(&settings);
        Ok(settings)
    }

    /// The user-configured system-file watch, current value first.
    pub fn system_files(&self) -> watch::Receiver<SystemFileWatch> {
        self.system_files.subscribe()
    }

    /// The throughput watch threshold for the network collectors, current
    /// value first.
    pub fn throughput_watch(&self) -> ThroughputWatchFeed {
        self.throughput.clone()
    }

    /// Starts read state for a user on first contact (nothing unread).
    pub async fn ensure_user(&self, user: &UserKey) -> Result<(), RemoteError> {
        if self.known_users.lock().contains(user) {
            return Ok(());
        }
        self.repo
            .ensure_user(user.as_str(), uplink_core::time::now_unix_ms())
            .await
            .map_err(Self::store_error)?;
        self.known_users.lock().insert(user.clone());
        Ok(())
    }

    /// Runs on the blocking pool: the store read is synchronous SQLite.
    pub async fn list(
        &self,
        user: &UserKey,
        query: &EventListQuery,
    ) -> Result<Vec<EventRecord>, RemoteError> {
        let filter = EventFilter {
            range: TimeRange::from_unix_ms(query.range.start_unix_ms, query.range.end_unix_ms),
            limit: query.effective_limit(),
            kinds: query
                .kinds
                .iter()
                .map(|kind| kind.id().into_owned())
                .collect(),
            min_criticality: query.min_criticality.map(EventCodec::stored_criticality),
            unread_only: query.unread_only,
            before_id: query.before_id,
        };
        let repo = self.repo.clone();
        let user = user.as_str().to_owned();
        let rows = Self::blocking(move || repo.list(&user, &filter)).await?;
        Ok(rows.into_iter().map(EventCodec::record).collect())
    }

    /// Runs on the blocking pool, like [`Self::list`].
    pub async fn unread_count(&self, user: &UserKey) -> Result<u32, RemoteError> {
        let repo = self.repo.clone();
        let user = user.as_str().to_owned();
        Self::blocking(move || repo.unread_count(&user)).await
    }

    async fn blocking<T: Send + 'static>(
        read: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, RemoteError> {
        tokio::task::spawn_blocking(read)
            .await
            .map_err(|err| RemoteError::new(ErrorCode::Internal, err.to_string()))?
            .map_err(Self::store_error)
    }

    /// Marks `ids` read for `user` only.
    pub async fn mark_read(&self, user: &UserKey, ids: Vec<i64>) -> Result<(), RemoteError> {
        let changed = self
            .repo
            .mark_read(user.as_str(), ids, uplink_core::time::now_unix_ms())
            .await
            .map_err(Self::store_error)?;
        if changed > 0 {
            self.read_state_changed(user);
        }
        Ok(())
    }

    /// Marks `ids` unread for `user` only.
    pub async fn mark_unread(&self, user: &UserKey, ids: Vec<i64>) -> Result<(), RemoteError> {
        let changed = self
            .repo
            .mark_unread(user.as_str(), ids, uplink_core::time::now_unix_ms())
            .await
            .map_err(Self::store_error)?;
        if changed > 0 {
            self.read_state_changed(user);
        }
        Ok(())
    }

    /// Marks every event up to `up_to_id` read for `user` only.
    pub async fn mark_all_read(&self, user: &UserKey, up_to_id: i64) -> Result<(), RemoteError> {
        let moved = self
            .repo
            .mark_all_read(user.as_str(), up_to_id, uplink_core::time::now_unix_ms())
            .await
            .map_err(Self::store_error)?;
        if moved {
            self.read_state_changed(user);
        }
        Ok(())
    }

    /// Every recorded event, as appended (`read` is the value for any user
    /// at the time of appending).
    pub fn subscribe_stream(&self) -> broadcast::Receiver<EventRecord> {
        self.stream.subscribe()
    }

    /// Users whose read state changed.
    pub fn subscribe_read_changes(&self) -> broadcast::Receiver<UserKey> {
        self.read_changes.subscribe()
    }

    /// Changes whenever some user's unread count may have changed.
    pub fn subscribe_generation(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    pub(crate) fn read_state_changed(&self, user: &UserKey) {
        self.bump_generation();
        let _ = self.read_changes.send(user.clone());
    }

    fn bump_generation(&self) {
        self.generation
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    fn store_error(err: StoreError) -> RemoteError {
        RemoteError::new(ErrorCode::Internal, err.to_string())
    }

    /// The row `draft` is stored as under `settings`, whose exclusions
    /// `matcher` holds compiled, or `None` when the settings drop it. Skips
    /// name resolution and dedup, so it suits rewriting recorded install
    /// rows, not recording new events.
    pub(crate) fn stored_row(
        settings: &EventSettings,
        matcher: &ExclusionMatcher,
        draft: &EventDraft,
    ) -> Option<NewEvent> {
        let criticality = DraftFilter::new(settings, matcher).admits(draft)?;
        Some(EventCodec::new_event(draft, criticality))
    }

    /// The exclusions of `settings`, compiled. An entry whose pattern cannot
    /// be used, or one past the total limits, is left out; the first
    /// [`SKIPPED_EXCLUSIONS_LOGGED`] are logged by kind and position, and the
    /// pattern text stays out of the log.
    pub(crate) fn compile_exclusions(settings: &EventSettings) -> ExclusionMatcher {
        let (matcher, skipped) = ExclusionMatcher::compile(settings);
        for entry in skipped.iter().take(SKIPPED_EXCLUSIONS_LOGGED) {
            tracing::warn!(
                kind = %entry.kind,
                index = entry.index,
                problem = %entry.problem,
                "event exclusion skipped"
            );
        }
        if skipped.len() > SKIPPED_EXCLUSIONS_LOGGED {
            tracing::warn!(
                skipped = skipped.len(),
                "more event exclusions were skipped than are listed"
            );
        }
        matcher
    }
}

/// The settings in force with their exclusions compiled, swapped together so
/// a draft is never filtered by one without the other.
struct ActiveSettings {
    settings: EventSettings,
    matcher: Arc<ExclusionMatcher>,
}

impl ActiveSettings {
    fn new(settings: EventSettings) -> Self {
        let matcher = Arc::new(EventsHub::compile_exclusions(&settings));
        Self { settings, matcher }
    }
}

/// The settings rules that decide whether a draft is recorded, ahead of
/// names, dedup and storage.
struct DraftFilter<'a> {
    settings: &'a EventSettings,
    matcher: &'a ExclusionMatcher,
}

impl<'a> DraftFilter<'a> {
    fn new(settings: &'a EventSettings, matcher: &'a ExclusionMatcher) -> Self {
        Self { settings, matcher }
    }

    /// The criticality to record `draft` at, or `None` when its kind is off,
    /// it is a system process its kind ignores, or it is excluded from its
    /// kind in [`ExcludedMode::Ignore`]. An excluded draft in
    /// [`ExcludedMode::Log`] is capped at `Log`.
    fn admits(&self, draft: &EventDraft) -> Option<Criticality> {
        let setting = self.settings.effective(&draft.kind);
        if !setting.enabled {
            return None;
        }
        if draft.system_process && self.settings.network_first_seen.ignores_system(&draft.kind) {
            return None;
        }
        let excluded = ExclusionKey::of(
            &draft.kind,
            draft.source_ref.as_ref(),
            &draft.fields,
            draft.path.as_deref(),
        )
        .is_some_and(|entity| self.matcher.excludes(&draft.kind, &entity));
        let exclusion_cap = match (excluded, self.settings.excluded_mode) {
            (false, _) => None,
            (true, ExcludedMode::Ignore) => return None,
            (true, ExcludedMode::Log) => Some(Criticality::Log),
        };
        let cap = match (draft.criticality_cap, exclusion_cap) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (cap, None) | (None, cap) => cap,
        };
        Some(match cap {
            Some(cap) => setting.criticality.min(cap),
            None => setting.criticality,
        })
    }
}

/// Mapping between wire event types and store rows.
struct EventCodec;

impl EventCodec {
    fn stored_criticality(criticality: Criticality) -> EventCriticality {
        match criticality {
            Criticality::Log => EventCriticality::Log,
            Criticality::Event => EventCriticality::Event,
            Criticality::Notify => EventCriticality::Notify,
            Criticality::Alert => EventCriticality::Alert,
        }
    }

    fn wire_criticality(criticality: EventCriticality) -> Criticality {
        match criticality {
            EventCriticality::Log => Criticality::Log,
            EventCriticality::Event => Criticality::Event,
            EventCriticality::Notify => Criticality::Notify,
            EventCriticality::Alert => Criticality::Alert,
        }
    }

    fn new_event(draft: &EventDraft, criticality: Criticality) -> NewEvent {
        NewEvent {
            ts_unix_ms: draft.ts_unix_ms,
            kind: draft.kind.id().into_owned(),
            criticality: Self::stored_criticality(criticality),
            title: draft.title.clone(),
            summary: draft.summary.clone(),
            details: draft.details.clone(),
            source_ref: draft
                .source_ref
                .as_ref()
                .and_then(|source| serde_json::to_string(source).ok()),
            dedup_key: draft.dedup_key.clone(),
            fields: draft
                .fields
                .iter()
                .map(|field| (field.key.clone(), field.value.clone()))
                .collect(),
            path: draft.path.clone(),
        }
    }

    /// A just-stored event: unread for every user unless it is a `Log` row,
    /// since no watermark can reach an id that did not exist yet.
    fn appended(id: i64, draft: EventDraft, criticality: Criticality) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: draft.ts_unix_ms,
            kind: draft.kind,
            criticality,
            title: draft.title,
            summary: draft.summary,
            details: draft.details,
            source_ref: draft.source_ref,
            dedup_key: draft.dedup_key,
            read: !criticality.tracks_read_state(),
            fields: draft.fields,
            path: draft.path,
        }
    }

    fn record(row: EventRow) -> EventRecord {
        let source_ref = row.source_ref.as_deref().and_then(|text| {
            serde_json::from_str::<SourceRef>(text)
                .inspect_err(
                    |err| tracing::debug!(id = row.id, %err, "unreadable event source_ref"),
                )
                .ok()
        });
        EventRecord {
            id: row.id,
            ts_unix_ms: row.ts_unix_ms,
            kind: EventKind::from_id(&row.kind),
            criticality: Self::wire_criticality(row.criticality),
            title: row.title,
            summary: row.summary,
            details: row.details,
            source_ref,
            dedup_key: row.dedup_key,
            read: row.read,
            fields: row
                .fields
                .into_iter()
                .map(|(key, value)| EventField { key, value })
                .collect(),
            path: row.path,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use uplink_collectors::service::MemorySettingsStore;

    use super::super::routing::test_support::RecordingAlerts;
    use super::*;
    use crate::runtime::test_support::TempStore;

    /// A hub over a temp store, in-memory settings and recorded built-in
    /// alerts.
    pub(crate) struct Fixture {
        pub temp: TempStore,
        pub settings: Arc<dyn SettingsStore>,
        pub alerts: Arc<RecordingAlerts>,
        pub hub: Arc<EventsHub>,
    }

    impl Fixture {
        pub async fn open() -> Self {
            let temp = TempStore::open().await;
            let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
            let alerts = Arc::new(RecordingAlerts::default());
            let hub = Self::hub(&temp, &settings, &alerts).await;
            Self {
                temp,
                settings,
                alerts,
                hub,
            }
        }

        /// Stores `settings` as they are and loads a new hub from them.
        pub async fn store_and_reload(&mut self, settings: &EventSettings) {
            self.settings
                .save_typed(&settings_key(PILLAR, SETTINGS_NAME), settings)
                .await
                .expect("store settings");
            self.hub = Self::hub(&self.temp, &self.settings, &self.alerts).await;
        }

        pub async fn hub(
            temp: &TempStore,
            settings: &Arc<dyn SettingsStore>,
            alerts: &Arc<RecordingAlerts>,
        ) -> Arc<EventsHub> {
            EventsHub::load(EventsHubDeps::new(
                temp.store.events(),
                settings.clone(),
                alerts.clone(),
            ))
            .await
            .expect("load hub")
        }
    }

    pub(crate) fn draft(kind: EventKind) -> EventDraft {
        EventDraft::new(kind, 1_000, "Title", "Summary")
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{HardwareClass, KindSetting, MAX_TOTAL_EXCLUSIONS};
    use uplink_proto::query::TimeRange as WireRange;

    use super::super::sink::EventSink;
    use super::test_support::{draft, Fixture};
    use super::*;

    fn user(name: &str) -> UserKey {
        UserKey(name.into())
    }

    fn everything() -> EventListQuery {
        EventListQuery::new(WireRange::new(0, i64::MAX), 100)
    }

    #[tokio::test]
    async fn a_disabled_kind_is_not_stored() {
        let fixture = Fixture::open().await;
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::DeviceAdded,
            KindSetting::new(false, Criticality::Event),
        );
        fixture.hub.set_settings(settings).await.expect("settings");
        let mut stream = fixture.hub.subscribe_stream();

        assert_eq!(
            fixture.hub.record(draft(EventKind::DeviceAdded)).await,
            None
        );
        assert!(stream.try_recv().is_err());
        let alice = user("win:alice");
        assert!(fixture
            .hub
            .list(&alice, &everything())
            .await
            .expect("list")
            .is_empty());
    }

    fn system(kind: EventKind) -> EventDraft {
        draft(kind).with_system_process(true)
    }

    #[tokio::test]
    async fn system_process_first_seen_drafts_are_dropped_by_default() {
        let fixture = Fixture::open().await;
        for kind in [
            EventKind::NetworkFirstSeen,
            EventKind::NetworkServiceFirstSeen,
        ] {
            assert_eq!(fixture.hub.record(system(kind.clone())).await, None);
            assert!(fixture.hub.record(draft(kind)).await.is_some());
        }
        for other in [EventKind::NetworkThroughput, EventKind::InstallAdded] {
            assert!(
                fixture.hub.record(system(other.clone())).await.is_some(),
                "{other:?} has no ignore option"
            );
        }
    }

    #[tokio::test]
    async fn each_ignore_option_covers_only_its_own_kind() {
        let fixture = Fixture::open().await;
        let mut settings = EventSettings::default();
        settings.network_first_seen.ignore_system_apps = false;
        fixture.hub.set_settings(settings).await.expect("settings");
        assert!(fixture
            .hub
            .record(system(EventKind::NetworkFirstSeen))
            .await
            .is_some());
        assert_eq!(
            fixture
                .hub
                .record(system(EventKind::NetworkServiceFirstSeen))
                .await,
            None
        );

        let mut settings = EventSettings::default();
        settings.network_first_seen.ignore_system_services = false;
        fixture.hub.set_settings(settings).await.expect("settings");
        assert!(fixture
            .hub
            .record(system(EventKind::NetworkServiceFirstSeen))
            .await
            .is_some());
        assert_eq!(
            fixture
                .hub
                .record(system(EventKind::NetworkFirstSeen))
                .await,
            None
        );

        let reloaded = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;
        assert!(reloaded.settings().network_first_seen.ignore_system_apps);
        assert!(
            !reloaded
                .settings()
                .network_first_seen
                .ignore_system_services
        );
    }

    fn about_app(kind: EventKind, app: &str) -> EventDraft {
        draft(kind).with_source_ref(SourceRef::NetworkApp {
            app_identity_id: app.into(),
        })
    }

    fn excluding(app: &str) -> EventSettings {
        ignoring(EventSettings::default().with_exclusion(
            &EventKind::NetworkThroughput,
            uplink_proto::events::EntityExclusion::new(app, "Excluded app", None),
        ))
    }

    /// `settings` dropping what they exclude instead of logging it.
    fn ignoring(settings: EventSettings) -> EventSettings {
        EventSettings {
            excluded_mode: ExcludedMode::Ignore,
            ..settings
        }
    }

    #[tokio::test]
    async fn an_excluded_apps_throughput_draft_is_dropped_and_others_are_kept() {
        let fixture = Fixture::open().await;
        fixture
            .hub
            .set_settings(excluding("app-1"))
            .await
            .expect("settings");
        let mut stream = fixture.hub.subscribe_stream();

        for direction in ["combined", "inbound", "outbound"] {
            let excluded = about_app(EventKind::NetworkThroughput, "app-1")
                .with_dedup_key(format!("thr:app-1:{direction}"));
            assert_eq!(fixture.hub.record(excluded).await, None, "{direction}");
        }
        assert!(stream.try_recv().is_err(), "nothing is streamed");

        let other_app = fixture
            .hub
            .record(about_app(EventKind::NetworkThroughput, "app-2"))
            .await;
        assert!(other_app.is_some());
        let first_seen = fixture
            .hub
            .record(about_app(EventKind::NetworkFirstSeen, "app-1"))
            .await;
        assert!(first_seen.is_some(), "other kinds of the same app are kept");
        let stored = fixture
            .hub
            .list(&user("unix:1"), &everything())
            .await
            .expect("list");
        assert_eq!(stored.len(), 2);
        assert!(fixture.alerts.raised().is_empty());

        fixture
            .hub
            .set_settings(EventSettings::default())
            .await
            .expect("settings");
        assert!(fixture
            .hub
            .record(about_app(EventKind::NetworkThroughput, "app-1"))
            .await
            .is_some());
    }

    fn entity_draft(kind: EventKind, source_ref: SourceRef, fields: &[(&str, &str)]) -> EventDraft {
        draft(kind)
            .with_source_ref(source_ref)
            .with_fields(fields.iter().copied())
    }

    #[tokio::test]
    async fn every_subject_kind_drops_only_its_excluded_entity() {
        use uplink_proto::events::{field, HardwareClass};
        let app = |id: &str| SourceRef::NetworkApp {
            app_identity_id: id.into(),
        };
        let package = |key: &str| SourceRef::InstallPackage { key: key.into() };
        let device = |id: &str| SourceRef::Device {
            device_id: id.into(),
        };
        let target = |id: &str| SourceRef::ReachabilityTarget {
            target_id: id.into(),
        };
        let component = |name: &'static str| {
            [
                (field::SERVICE_STATUS, "degraded"),
                (field::COMPONENT, name),
            ]
        };
        let action =
            |target: &'static str| [(field::ACTION, "end_process"), (field::TARGET, target)];
        let cases: Vec<(EventKind, EventDraft, EventDraft)> = vec![
            (
                EventKind::NetworkFirstSeen,
                entity_draft(EventKind::NetworkFirstSeen, app("a"), &[]),
                entity_draft(EventKind::NetworkFirstSeen, app("b"), &[]),
            ),
            (
                EventKind::NetworkServiceFirstSeen,
                entity_draft(EventKind::NetworkServiceFirstSeen, app("a"), &[]),
                entity_draft(EventKind::NetworkServiceFirstSeen, app("b"), &[]),
            ),
            (
                EventKind::NetworkThroughput,
                entity_draft(EventKind::NetworkThroughput, app("a"), &[]),
                entity_draft(EventKind::NetworkThroughput, app("b"), &[]),
            ),
            (
                EventKind::InstallAdded,
                entity_draft(EventKind::InstallAdded, package("a"), &[]),
                entity_draft(EventKind::InstallAdded, package("b"), &[]),
            ),
            (
                EventKind::DeviceAdded,
                entity_draft(EventKind::DeviceAdded, device("a"), &[]),
                entity_draft(EventKind::DeviceAdded, device("b"), &[]),
            ),
            (
                EventKind::HardwareChanged(HardwareClass::Gpu),
                entity_draft(
                    EventKind::HardwareChanged(HardwareClass::Gpu),
                    device("a"),
                    &[],
                ),
                entity_draft(
                    EventKind::HardwareChanged(HardwareClass::Gpu),
                    device("b"),
                    &[],
                ),
            ),
            (
                EventKind::ReachabilityIncident,
                entity_draft(EventKind::ReachabilityIncident, target("a"), &[]),
                entity_draft(EventKind::ReachabilityIncident, target("b"), &[]),
            ),
            (
                EventKind::AgentServiceChanged,
                draft(EventKind::AgentServiceChanged).with_fields(component("a")),
                draft(EventKind::AgentServiceChanged).with_fields(component("b")),
            ),
            (
                EventKind::SystemFileChanged,
                draft(EventKind::SystemFileChanged).with_path("/etc/a"),
                draft(EventKind::SystemFileChanged).with_path("/etc/b"),
            ),
            (
                EventKind::AgentVersionChanged,
                draft(EventKind::AgentVersionChanged).with_field(field::VERSION, "1.0.0"),
                draft(EventKind::AgentVersionChanged).with_field(field::VERSION, "1.0.1"),
            ),
            (
                EventKind::EntityAction,
                draft(EventKind::EntityAction).with_fields(action("a")),
                draft(EventKind::EntityAction).with_fields(action("b")),
            ),
            (
                EventKind::Other("usb_mounted".into()),
                draft(EventKind::Other("usb_mounted".into())).with_path("/media/a"),
                draft(EventKind::Other("usb_mounted".into())).with_path("/media/b"),
            ),
        ];

        for mode in [ExcludedMode::Ignore, ExcludedMode::Log] {
            for (kind, excluded, other) in cases.clone() {
                let fixture = Fixture::open().await;
                let mut alerting = EventSettings::default();
                alerting
                    .kinds
                    .insert(kind.clone(), KindSetting::new(true, Criticality::Alert));
                let entity = ExclusionKey::of(
                    &kind,
                    excluded.source_ref.as_ref(),
                    &excluded.fields,
                    excluded.path.as_deref(),
                )
                .expect("entity");
                let settings = EventSettings {
                    excluded_mode: mode,
                    ..alerting.with_exclusion(&kind, entity.into_exclusion())
                };
                let mut fixture = fixture;
                if matches!(kind, EventKind::Other(_)) {
                    // Only a stored value can bring one in.
                    fixture.store_and_reload(&settings).await;
                }
                fixture.hub.set_settings(settings).await.expect("settings");
                let generation = fixture.hub.subscribe_generation();

                let recorded = fixture.hub.record(excluded.clone()).await;
                match mode {
                    ExcludedMode::Ignore => assert_eq!(recorded, None, "{kind}"),
                    ExcludedMode::Log => {
                        let record = recorded.expect("logged");
                        assert_eq!(record.criticality, Criticality::Log, "{kind}");
                        assert!(record.read, "{kind}");
                    }
                }
                assert!(fixture.alerts.raised().is_empty(), "{kind} {mode:?}");
                assert!(!generation.has_changed().expect("open"), "{kind} {mode:?}");
                let other = fixture.hub.record(other).await.expect("kept");
                assert_eq!(other.criticality, Criticality::Alert, "{kind} {mode:?}");
                assert_eq!(fixture.alerts.raised().len(), 1, "{kind} {mode:?}");

                let same_entity_other_kind = EventDraft {
                    kind: EventKind::AgentUpdateAvailable,
                    ..excluded.clone()
                };
                assert!(
                    fixture.hub.record(same_entity_other_kind).await.is_some(),
                    "{kind}"
                );

                fixture.hub.set_settings(alerting).await.expect("settings");
                let restored = fixture.hub.record(excluded).await.expect("recorded");
                assert_eq!(restored.criticality, Criticality::Alert, "{kind} {mode:?}");
            }
        }
    }

    #[tokio::test]
    async fn an_excluded_draft_is_logged_in_log_mode_and_dropped_in_ignore_mode() {
        let fixture = Fixture::open().await;
        let kind = EventKind::NetworkThroughput;
        let mut settings = EventSettings::default().with_exclusion(
            &kind,
            uplink_proto::events::EntityExclusion::new("app-1", "Excluded app", None),
        );
        settings
            .kinds
            .insert(kind.clone(), KindSetting::new(true, Criticality::Alert));
        assert_eq!(settings.excluded_mode, ExcludedMode::Log, "the default");
        fixture
            .hub
            .set_settings(settings.clone())
            .await
            .expect("settings");
        let alice = user("win:alice");
        fixture.hub.ensure_user(&alice).await.expect("ensure");
        let mut stream = fixture.hub.subscribe_stream();
        let generation = fixture.hub.subscribe_generation();

        let logged = fixture
            .hub
            .record(about_app(kind.clone(), "app-1").with_dedup_key("thr:app-1"))
            .await
            .expect("logged");
        assert_eq!(logged.criticality, Criticality::Log);
        assert!(logged.read, "a Log row is never unread");
        assert_eq!(stream.try_recv().expect("streamed"), logged);
        assert_eq!(fixture.hub.unread_count(&alice).await.expect("count"), 0);
        assert!(!generation.has_changed().expect("open"));
        assert!(fixture.alerts.raised().is_empty(), "no builtin alert");
        assert_eq!(
            fixture
                .hub
                .record(about_app(kind.clone(), "app-1").with_dedup_key("thr:app-1"))
                .await,
            None,
            "a logged row is deduplicated like any other"
        );
        let capped = fixture
            .hub
            .record(about_app(kind.clone(), "app-1").with_criticality_cap(Criticality::Event))
            .await
            .expect("logged");
        assert_eq!(capped.criticality, Criticality::Log, "the lower cap wins");

        let kept = fixture
            .hub
            .record(about_app(kind.clone(), "app-2"))
            .await
            .expect("kept");
        assert_eq!(kept.criticality, Criticality::Alert);
        assert_eq!(fixture.alerts.raised().len(), 1);
        let listed = fixture.hub.list(&alice, &everything()).await.expect("list");
        assert_eq!(listed.len(), 3);
        assert!(listed
            .iter()
            .filter(|record| record.id != kept.id)
            .all(|record| record.criticality == Criticality::Log && record.read));
        assert_eq!(fixture.hub.unread_count(&alice).await.expect("count"), 1);

        fixture
            .hub
            .set_settings(ignoring(settings))
            .await
            .expect("settings");
        let mut stream = fixture.hub.subscribe_stream();
        assert_eq!(
            fixture.hub.record(about_app(kind.clone(), "app-1")).await,
            None
        );
        assert!(stream.try_recv().is_err(), "nothing is streamed");
        let kept = fixture
            .hub
            .record(about_app(kind, "app-2"))
            .await
            .expect("kept");
        assert_eq!(kept.criticality, Criticality::Alert);
        assert_eq!(fixture.alerts.raised().len(), 2);
    }

    #[test]
    fn a_stored_row_follows_the_excluded_mode() {
        let kind = EventKind::InstallAdded;
        let package = |key: &str| {
            draft(kind.clone()).with_source_ref(SourceRef::InstallPackage { key: key.into() })
        };
        let (excluded, other) = (package("pkg-1"), package("pkg-2"));
        let entity = ExclusionKey::of(
            &kind,
            excluded.source_ref.as_ref(),
            &excluded.fields,
            excluded.path.as_deref(),
        )
        .expect("entity");
        let mut settings = EventSettings::default();
        settings
            .kinds
            .insert(kind.clone(), KindSetting::new(true, Criticality::Notify));
        let settings = settings.with_exclusion(&kind, entity.into_exclusion());
        let matcher = EventsHub::compile_exclusions(&settings);

        let row = EventsHub::stored_row(&settings, &matcher, &excluded).expect("logged");
        assert_eq!(row.criticality, EventCriticality::Log);
        let row = EventsHub::stored_row(&settings, &matcher, &other).expect("kept");
        assert_eq!(row.criticality, EventCriticality::Notify);

        let settings = ignoring(settings);
        assert!(EventsHub::stored_row(&settings, &matcher, &excluded).is_none());
        let row = EventsHub::stored_row(&settings, &matcher, &other).expect("kept");
        assert_eq!(row.criticality, EventCriticality::Notify);
    }

    #[tokio::test]
    async fn service_lifecycle_changes_are_never_filtered() {
        use uplink_proto::events::field;
        let fixture = Fixture::open().await;
        let settings = EventSettings::default().with_exclusion(
            &EventKind::AgentServiceChanged,
            uplink_proto::events::EntityExclusion::new("queue", "queue", None),
        );
        fixture.hub.set_settings(settings).await.expect("settings");
        let lifecycle =
            draft(EventKind::AgentServiceChanged).with_field(field::SERVICE_STATUS, "started");
        assert!(fixture.hub.record(lifecycle).await.is_some());
    }

    #[tokio::test]
    async fn exclusions_and_the_system_filter_apply_independently() {
        let fixture = Fixture::open().await;
        let mut settings = excluding("app-1");
        settings.network_first_seen.ignore_system_apps = false;
        fixture.hub.set_settings(settings).await.expect("settings");

        let system_throughput =
            about_app(EventKind::NetworkThroughput, "app-2").with_system_process(true);
        assert!(fixture.hub.record(system_throughput).await.is_some());
        let excluded_system =
            about_app(EventKind::NetworkThroughput, "app-1").with_system_process(true);
        assert_eq!(fixture.hub.record(excluded_system).await, None);
        let system_first_seen =
            about_app(EventKind::NetworkFirstSeen, "app-1").with_system_process(true);
        assert!(fixture.hub.record(system_first_seen).await.is_some());
        assert_eq!(
            fixture
                .hub
                .record(
                    about_app(EventKind::NetworkServiceFirstSeen, "app-1")
                        .with_system_process(true)
                )
                .await,
            None,
            "the service kind still ignores system processes"
        );

        let reloaded = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;
        assert!(reloaded
            .settings()
            .is_excluded(&EventKind::NetworkThroughput, "app-1"));
        assert_eq!(
            reloaded
                .record(about_app(EventKind::NetworkThroughput, "app-1"))
                .await,
            None,
            "the exclusion persists across a reload"
        );
    }

    #[tokio::test]
    async fn invalid_system_file_exclusions_are_refused() {
        let fixture = Fixture::open().await;
        let mut settings = EventSettings::default();
        settings.exclusions.insert(
            EventKind::SystemFileChanged,
            [
                uplink_proto::events::EntityExclusion::new("file-1", "x", None)
                    .with_pattern("(unclosed"),
            ]
            .into_iter()
            .collect(),
        );
        let err = fixture
            .hub
            .set_settings(settings)
            .await
            .expect_err("refused");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(fixture.hub.settings(), EventSettings::default());
    }

    fn file_created(path: &str) -> EventDraft {
        use uplink_proto::events::field;
        draft(EventKind::SystemFileChanged)
            .with_field(field::FILE_PATH, path)
            .with_field(field::CHANGE, "created")
            .with_path(path)
    }

    #[tokio::test]
    async fn a_system_file_create_matching_a_pattern_is_dropped_or_logged_by_mode() {
        use uplink_proto::events::ExclusionPattern;
        let kind = EventKind::SystemFileChanged;
        let dropped = if cfg!(windows) {
            r"C:\Windows\System32\drivers\etc\hosts.tmp"
        } else {
            "/etc/hosts.tmp"
        };
        let kept = if cfg!(windows) {
            r"C:\Windows\System32\drivers\etc\hosts"
        } else {
            "/etc/hosts"
        };
        let entity = ExclusionKey::of(&kind, None, &file_created(dropped).fields, Some(dropped))
            .expect("a system file has an entity");
        assert_eq!(entity.pattern, Some(ExclusionPattern::for_path(dropped)));
        let mut alerting = EventSettings::default();
        alerting
            .kinds
            .insert(kind.clone(), KindSetting::new(true, Criticality::Alert));
        let logging = alerting.with_exclusion(&kind, entity.into_pattern_exclusion());

        let fixture = Fixture::open().await;
        fixture
            .hub
            .set_settings(ignoring(logging.clone()))
            .await
            .expect("settings");
        assert_eq!(fixture.hub.record(file_created(dropped)).await, None);
        let other = fixture.hub.record(file_created(kept)).await.expect("kept");
        assert_eq!(other.criticality, Criticality::Alert);

        fixture.hub.set_settings(logging).await.expect("settings");
        let logged = fixture
            .hub
            .record(file_created(dropped).with_dedup_key("again"))
            .await
            .expect("logged");
        assert_eq!(logged.criticality, Criticality::Log);
        assert!(logged.read);
        assert_eq!(
            fixture.alerts.raised().len(),
            1,
            "only the kept file alerted"
        );
    }

    #[tokio::test]
    async fn a_reachability_exclusion_matches_the_stored_targets_address() {
        use uplink_collectors::service::settings_key;
        use uplink_proto::events::field;
        use uplink_proto::reachability::Target;
        let fixture = Fixture::open().await;
        fixture
            .settings
            .save_typed(
                &settings_key(uplink_proto::reachability::PILLAR, "targets"),
                &vec![
                    Target::new("t-1", "gateway.example"),
                    Target::new("t-2", "dns.example"),
                ],
            )
            .await
            .expect("targets");
        let kind = EventKind::ReachabilityIncident;
        let incident = |id: &str| {
            draft(kind.clone())
                .with_field(field::TARGET, id)
                .with_source_ref(SourceRef::ReachabilityTarget {
                    target_id: id.into(),
                })
        };
        let settings = ignoring(
            EventSettings::default().with_exclusion(
                &kind,
                uplink_proto::events::EntityExclusion::new("excluded", "Gateway", None)
                    .with_pattern(r"^gateway\.example$"),
            ),
        );
        fixture.hub.set_settings(settings).await.expect("settings");

        assert_eq!(fixture.hub.record(incident("t-1")).await, None);
        let kept = fixture.hub.record(incident("t-2")).await.expect("kept");
        assert!(kept
            .fields
            .iter()
            .any(|entry| entry.key == field::REMOTE_HOST && entry.value == "dns.example"));
    }

    fn at_path(kind: EventKind, app: &str, path: &str, services: Option<&str>) -> EventDraft {
        let mut draft = about_app(kind, app)
            .with_field(uplink_proto::events::field::EXE_PATH, path)
            .with_path(path);
        if let Some(services) = services {
            draft = draft.with_field(uplink_proto::events::field::SERVICES, services);
        }
        draft
    }

    fn pattern_entry(key: &str, pattern: String) -> uplink_proto::events::EntityExclusion {
        uplink_proto::events::EntityExclusion::new(key, "Excluded", None).with_pattern(pattern)
    }

    #[tokio::test]
    async fn a_pattern_exclusion_drops_drafts_whose_path_matches() {
        use uplink_proto::events::ExclusionPattern;
        let fixture = Fixture::open().await;
        let kind = EventKind::NetworkThroughput;
        let settings = ignoring(EventSettings::default().with_exclusion(
            &kind,
            pattern_entry(
                "app-1",
                ExclusionPattern::for_path("/opt/app/1.2.3/bin/app"),
            ),
        ));
        fixture.hub.set_settings(settings).await.expect("settings");

        let updated = at_path(kind.clone(), "app-9", "/opt/app/1.2.4/bin/app", None);
        assert_eq!(fixture.hub.record(updated).await, None);
        let same_key_elsewhere = at_path(kind.clone(), "app-1", "/usr/bin/curl", None);
        assert!(
            fixture.hub.record(same_key_elsewhere).await.is_some(),
            "a pattern entry matches by path, not by its key"
        );
        assert!(
            fixture.hub.record(about_app(kind, "app-1")).await.is_some(),
            "a draft without a path never matches a pattern"
        );
    }

    #[tokio::test]
    async fn service_exclusions_do_not_reach_other_services_of_the_same_program() {
        use uplink_proto::events::ExclusionPattern;
        let svchost = r"C:\Windows\System32\svchost.exe";
        let kind = EventKind::NetworkServiceFirstSeen;
        let fixture = Fixture::open().await;
        let settings = ignoring(
            EventSettings::default()
                .with_exclusion(
                    &kind,
                    pattern_entry(
                        "svc-dns",
                        ExclusionPattern::for_service(svchost, "Dnscache"),
                    ),
                )
                .with_exclusion(
                    &kind,
                    uplink_proto::events::EntityExclusion::new("svc-bits", "BITS", None),
                ),
        );
        fixture.hub.set_settings(settings).await.expect("settings");

        let service = |app: &str, name: &str| at_path(kind.clone(), app, svchost, Some(name));
        assert_eq!(fixture.hub.record(service("svc-x", "Dnscache")).await, None);
        assert_eq!(fixture.hub.record(service("svc-bits", "BITS")).await, None);
        assert!(fixture
            .hub
            .record(service("svc-wcm", "Wcmsvc"))
            .await
            .is_some());
    }

    #[tokio::test]
    async fn exclusions_compile_once_per_settings_change() {
        let fixture = Fixture::open().await;
        let kind = EventKind::NetworkThroughput;
        let settings =
            EventSettings::default().with_exclusion(&kind, pattern_entry("app-1", "^/a$".into()));
        fixture
            .hub
            .set_settings(settings.clone())
            .await
            .expect("settings");
        let compiled = fixture.hub.exclusion_matcher();
        assert!(!compiled.is_empty());
        for path in ["/a", "/b", "/a"] {
            let _ = fixture
                .hub
                .record(at_path(kind.clone(), "app", path, None))
                .await;
        }
        assert!(
            Arc::ptr_eq(&compiled, &fixture.hub.exclusion_matcher()),
            "recording reuses the compiled exclusions"
        );

        let mut refused = settings.clone();
        refused.network_throughput.combined.threshold_mbps = 0;
        fixture
            .hub
            .set_settings(refused)
            .await
            .expect_err("refused");
        assert!(Arc::ptr_eq(&compiled, &fixture.hub.exclusion_matcher()));

        fixture.hub.set_settings(settings).await.expect("settings");
        assert!(
            !Arc::ptr_eq(&compiled, &fixture.hub.exclusion_matcher()),
            "a settings change compiles anew"
        );
    }

    #[tokio::test]
    async fn exclusions_of_unknown_kinds_are_kept_but_not_added() {
        let mut fixture = Fixture::open().await;
        let kind = EventKind::Other("usb_mounted".into());
        let stored =
            EventSettings::default().with_exclusion(&kind, pattern_entry("one", "^/a$".into()));

        let refused = fixture
            .hub
            .set_settings(stored.clone())
            .await
            .expect_err("a new entry");
        assert_eq!(refused.code, ErrorCode::BadRequest);
        assert_eq!(fixture.hub.settings(), EventSettings::default());

        fixture.store_and_reload(&stored).await;
        let saved = fixture
            .hub
            .set_settings(fixture.hub.settings())
            .await
            .expect("stored entries survive a save");
        assert_eq!(saved, stored);
        fixture
            .hub
            .set_settings(stored.with_exclusion(&kind, pattern_entry("two", "^/b$".into())))
            .await
            .expect_err("a second entry");
        assert_eq!(fixture.hub.settings(), stored);
    }

    #[tokio::test]
    async fn an_oversized_stored_value_loads_with_the_excess_skipped() {
        let mut fixture = Fixture::open().await;
        let mut stored = ignoring(EventSettings::default());
        for index in 0..MAX_TOTAL_EXCLUSIONS + 8 {
            stored = stored.with_exclusion(
                &EventKind::Other(format!("kind-{index:05}")),
                pattern_entry("entry", format!("^/{index}/a{{3000}}$")),
            );
        }
        fixture.store_and_reload(&stored).await;

        assert_eq!(fixture.hub.settings(), stored);
        assert!(!fixture.hub.exclusion_matcher().is_empty());
        let (_, skipped) = ExclusionMatcher::compile(&stored);
        assert!(skipped.len() > 8, "{}", skipped.len());
        fixture
            .hub
            .set_settings(stored)
            .await
            .expect_err("over the limits");
    }

    #[tokio::test]
    async fn a_stored_pattern_that_cannot_compile_is_skipped_at_load() {
        let fixture = Fixture::open().await;
        let kind = EventKind::NetworkThroughput;
        let mut stored = ignoring(EventSettings::default());
        stored.exclusions.insert(
            kind.clone(),
            [
                pattern_entry("app-0", "(unclosed".into()),
                pattern_entry("app-1", "^/opt/good$".into()),
                uplink_proto::events::EntityExclusion::new("app-2", "Legacy", None),
            ]
            .into_iter()
            .collect(),
        );
        fixture
            .settings
            .save_typed(&settings_key(PILLAR, SETTINGS_NAME), &stored)
            .await
            .expect("save");

        let hub = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;
        assert_eq!(hub.settings(), stored, "the stored settings load unchanged");
        assert_eq!(
            hub.record(at_path(kind.clone(), "app-9", "/opt/good", None))
                .await,
            None
        );
        assert_eq!(hub.record(about_app(kind.clone(), "app-2")).await, None);
        assert!(hub
            .record(at_path(kind, "app-0", "(unclosed", None))
            .await
            .is_some());
    }

    #[tokio::test]
    async fn a_log_row_never_counts_as_unread() {
        let fixture = Fixture::open().await;
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::DeviceAdded,
            KindSetting::new(true, Criticality::Log),
        );
        fixture.hub.set_settings(settings).await.expect("settings");
        let alice = user("win:alice");
        fixture.hub.ensure_user(&alice).await.expect("ensure");
        let generation = fixture.hub.subscribe_generation();

        let record = fixture
            .hub
            .record(draft(EventKind::DeviceAdded))
            .await
            .expect("stored");
        assert_eq!(record.criticality, Criticality::Log);
        assert!(record.read);
        assert_eq!(fixture.hub.unread_count(&alice).await.expect("count"), 0);
        assert!(
            !generation.has_changed().expect("open"),
            "a Log append changes nobody's count"
        );
        let listed = fixture.hub.list(&alice, &everything()).await.expect("list");
        assert!(listed[0].read);
    }

    #[tokio::test]
    async fn entity_action_events_are_capped_and_stored_once_per_job() {
        let fixture = Fixture::open().await;
        let job = |key: &str| draft(EventKind::EntityAction).with_dedup_key(key);
        let first = fixture
            .hub
            .record(job("entity:job-1"))
            .await
            .expect("stored");
        assert_eq!(first.criticality, Criticality::Event, "the default");
        assert_eq!(fixture.hub.record(job("entity:job-1")).await, None);
        let inspect = fixture
            .hub
            .record(job("entity:job-2").with_criticality_cap(Criticality::Log))
            .await
            .expect("stored");
        assert_eq!(inspect.criticality, Criticality::Log);

        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::EntityAction,
            KindSetting::new(false, Criticality::Alert),
        );
        fixture.hub.set_settings(settings).await.expect("settings");
        assert_eq!(
            fixture
                .hub
                .record(job("entity:job-3").with_criticality_cap(Criticality::Log))
                .await,
            None,
            "the kind setting still applies"
        );
    }

    #[tokio::test]
    async fn event_and_notify_rows_count_as_unread_and_raise_no_alert() {
        let fixture = Fixture::open().await;
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::DeviceAdded,
            KindSetting::new(true, Criticality::Event),
        );
        fixture.hub.set_settings(settings).await.expect("settings");
        let alice = user("win:alice");
        fixture.hub.ensure_user(&alice).await.expect("ensure");

        let event = fixture
            .hub
            .record(draft(EventKind::DeviceAdded))
            .await
            .expect("stored");
        assert_eq!(event.criticality, Criticality::Event);
        assert!(!event.read);
        let notify = fixture
            .hub
            .record(draft(EventKind::ReachabilityIncident))
            .await
            .expect("stored");
        assert_eq!(notify.criticality, Criticality::Notify, "the default");
        assert!(!notify.read);

        assert_eq!(fixture.hub.unread_count(&alice).await.expect("count"), 2);
        let listed = fixture.hub.list(&alice, &everything()).await.expect("list");
        assert_eq!(
            listed
                .iter()
                .map(|record| record.criticality)
                .collect::<Vec<_>>(),
            vec![Criticality::Notify, Criticality::Event]
        );
        let mut notify_and_above = everything();
        notify_and_above.min_criticality = Some(Criticality::Notify);
        let listed = fixture
            .hub
            .list(&alice, &notify_and_above)
            .await
            .expect("list");
        assert_eq!(listed, vec![notify]);
        assert!(fixture.alerts.raised().is_empty());
    }

    /// Settings saved before `Notify` existed (no schema marker) load on the
    /// four-level scale: old `Event` notified, so it becomes `Notify`, and
    /// kinds left at the old default take the new default.
    #[tokio::test]
    async fn settings_saved_on_the_three_level_scale_load_upgraded() {
        #[derive(serde::Serialize)]
        struct ThreeLevel {
            kinds: std::collections::BTreeMap<EventKind, KindSetting>,
        }
        let fixture = Fixture::open().await;
        let legacy = ThreeLevel {
            kinds: [
                (
                    EventKind::InstallAdded,
                    KindSetting::new(true, Criticality::Event),
                ),
                (
                    EventKind::ReachabilityIncident,
                    KindSetting::new(true, Criticality::Log),
                ),
                (
                    EventKind::Other("alert_fired".into()),
                    KindSetting::new(true, Criticality::Event),
                ),
                (
                    EventKind::SystemFileChanged,
                    KindSetting::new(false, Criticality::Log),
                ),
                (
                    EventKind::DeviceAdded,
                    KindSetting::new(true, Criticality::Alert),
                ),
            ]
            .into_iter()
            .collect(),
        };
        fixture
            .settings
            .save_typed(&settings_key(PILLAR, SETTINGS_NAME), &legacy)
            .await
            .expect("save legacy");

        let hub = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;
        let settings = hub.settings();
        assert_eq!(
            settings.schema_version,
            uplink_proto::events::EVENT_SETTINGS_SCHEMA
        );
        let level = |kind: EventKind| settings.effective(&kind);
        assert_eq!(
            level(EventKind::InstallAdded),
            KindSetting::new(true, Criticality::Notify)
        );
        assert_eq!(
            level(EventKind::ReachabilityIncident),
            KindSetting::new(true, Criticality::Notify)
        );
        assert!(!settings
            .kinds
            .contains_key(&EventKind::Other("alert_fired".into())));
        assert_eq!(
            level(EventKind::SystemFileChanged),
            KindSetting::new(false, Criticality::Log)
        );
        assert_eq!(
            level(EventKind::DeviceAdded),
            KindSetting::new(true, Criticality::Alert)
        );
        assert_eq!(
            level(EventKind::DeviceRemoved),
            KindSetting::new(true, Criticality::Log),
            "a kind with no saved entry takes the new default"
        );

        let record = hub
            .record(draft(EventKind::InstallAdded))
            .await
            .expect("stored");
        assert_eq!(record.criticality, Criticality::Notify);
    }

    #[tokio::test]
    async fn fields_and_path_survive_storage() {
        let fixture = Fixture::open().await;
        let appended = fixture
            .hub
            .record(
                draft(EventKind::InstallAdded)
                    .with_field("publisher", "Contoso")
                    .with_path("/opt/contoso"),
            )
            .await
            .expect("stored");
        let listed = fixture
            .hub
            .list(&user("unix:1"), &everything())
            .await
            .expect("list");
        assert_eq!(listed[0].fields, appended.fields);
        assert_eq!(
            listed[0].fields,
            vec![EventField::new("publisher", "Contoso")]
        );
        assert_eq!(listed[0].path.as_deref(), Some("/opt/contoso"));
    }

    #[tokio::test]
    async fn a_repeat_inside_the_dedup_window_is_dropped() {
        let fixture = Fixture::open().await;
        let keyed = |ts| EventDraft {
            ts_unix_ms: ts,
            ..draft(EventKind::NetworkFirstSeen).with_dedup_key("net:app-1")
        };
        assert!(fixture.hub.record(keyed(1_000)).await.is_some());
        assert_eq!(fixture.hub.record(keyed(1_000 + 60_000)).await, None);
        let window = i64::try_from(DEFAULT_DEDUP_WINDOW.as_millis()).unwrap();
        assert!(fixture.hub.record(keyed(1_001 + window)).await.is_some());
        assert_eq!(
            fixture
                .hub
                .list(&user("unix:1"), &everything())
                .await
                .expect("list")
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn alert_criticality_raises_one_builtin_alert() {
        let fixture = Fixture::open().await;
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::HardwareChanged(HardwareClass::Gpu),
            KindSetting::new(true, Criticality::Alert),
        );
        fixture.hub.set_settings(settings).await.expect("settings");

        fixture
            .hub
            .record(draft(EventKind::InstallAdded))
            .await
            .expect("event");
        assert!(fixture.alerts.raised().is_empty());
        let record = fixture
            .hub
            .record(draft(EventKind::HardwareChanged(HardwareClass::Gpu)))
            .await
            .expect("alert");

        let raised = fixture.alerts.raised();
        assert_eq!(raised.len(), 1);
        assert_eq!(raised[0].rule_id, "builtin:events:hardware_changed.gpu");
        assert_eq!(raised[0].details["event_id"], record.id.to_string());
    }

    #[tokio::test]
    async fn a_stale_alert_fired_setting_creates_no_builtin_rule() {
        #[derive(serde::Serialize)]
        struct Stored {
            schema_version: u32,
            kinds: std::collections::BTreeMap<EventKind, KindSetting>,
        }
        let fixture = Fixture::open().await;
        let stale = Stored {
            schema_version: uplink_proto::events::EVENT_SETTINGS_SCHEMA,
            kinds: [(
                EventKind::Other("alert_fired".into()),
                KindSetting::new(true, Criticality::Alert),
            )]
            .into_iter()
            .collect(),
        };
        fixture
            .settings
            .save_typed(&settings_key(PILLAR, SETTINGS_NAME), &stale)
            .await
            .expect("save stale");

        let hub = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;

        assert!(!hub
            .settings()
            .kinds
            .contains_key(&EventKind::Other("alert_fired".into())));
        assert!(fixture.alerts.raised().is_empty());
    }

    #[tokio::test]
    async fn records_round_trip_through_the_store() {
        let fixture = Fixture::open().await;
        let draft = draft(EventKind::Other("from_the_future".into()))
            .with_details("d")
            .with_source_ref(SourceRef::NetworkApp {
                app_identity_id: "app-1".into(),
            })
            .with_dedup_key("k");
        let appended = fixture.hub.record(draft).await.expect("stored");
        assert!(!appended.read);
        let listed = fixture
            .hub
            .list(&user("unix:1"), &everything())
            .await
            .expect("list");
        assert_eq!(listed, vec![appended]);
    }

    #[tokio::test]
    async fn invalid_settings_are_refused_and_valid_ones_persist_and_publish() {
        let fixture = Fixture::open().await;
        let mut files = fixture.hub.system_files();
        let mut bad = EventSettings::default();
        bad.system_files.extra_paths.push("relative/path".into());
        let err = fixture.hub.set_settings(bad).await.expect_err("refused");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(!files.has_changed().expect("open"));

        let mut good = EventSettings::default();
        let absolute = if cfg!(windows) {
            r"C:\Windows\System32\drivers\etc\hosts"
        } else {
            "/etc/hosts"
        };
        good.system_files.extra_paths.push(absolute.into());
        good.kinds.insert(
            EventKind::DeviceRemoved,
            KindSetting::new(false, Criticality::Log),
        );
        fixture
            .hub
            .set_settings(good.clone())
            .await
            .expect("stored");
        assert!(files.has_changed().expect("open"));
        assert_eq!(*files.borrow_and_update(), good.system_files);

        let reloaded = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;
        assert_eq!(reloaded.settings(), good);
        assert_eq!(*reloaded.system_files().borrow(), good.system_files);
    }

    #[tokio::test]
    async fn throughput_settings_reach_the_watch_feed_and_refused_ones_do_not() {
        let fixture = Fixture::open().await;
        let feed = fixture.hub.throughput_watch().handle();
        assert_eq!(feed.current().map(|t| t.bps), Some(125_000_000));

        let mut changed = EventSettings::default();
        changed.network_throughput.combined.threshold_mbps = 5;
        fixture
            .hub
            .set_settings(changed.clone())
            .await
            .expect("set");
        assert_eq!(feed.current().map(|t| t.bps), Some(625_000));

        let mut bad = changed.clone();
        bad.network_throughput.combined.threshold_mbps = 0;
        fixture.hub.set_settings(bad).await.expect_err("refused");
        assert_eq!(feed.current().map(|t| t.bps), Some(625_000));

        changed.kinds.insert(
            EventKind::NetworkThroughput,
            KindSetting::new(false, Criticality::Event),
        );
        fixture.hub.set_settings(changed).await.expect("set");
        assert_eq!(feed.current(), None);
    }

    #[tokio::test]
    async fn run_drains_the_sink_until_shutdown() {
        let fixture = Fixture::open().await;
        let (sink, drafts) = EventSink::channel(16);
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(fixture.hub.clone().run(drafts, shutdown.clone()));
        let mut stream = fixture.hub.subscribe_stream();

        assert!(sink.emit(draft(EventKind::InstallAdded)));
        assert!(sink.emit(draft(EventKind::InstallRemoved)));
        let first = tokio::time::timeout(Duration::from_secs(5), stream.recv())
            .await
            .expect("in time")
            .expect("appended");
        let second = tokio::time::timeout(Duration::from_secs(5), stream.recv())
            .await
            .expect("in time")
            .expect("appended");
        assert_eq!(
            (first.kind, second.kind),
            (EventKind::InstallAdded, EventKind::InstallRemoved)
        );
        assert!(first.id < second.id);

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("stops")
            .expect("no panic");
    }

    /// Makes every insert into `events` fail until [`Self::release`].
    struct WriteBlock(rusqlite::Connection);

    impl WriteBlock {
        fn engage(fixture: &Fixture) -> Self {
            let conn = rusqlite::Connection::open(&fixture.temp.store.config().db_path)
                .expect("open second connection");
            conn.busy_timeout(Duration::from_secs(5)).expect("timeout");
            conn.execute_batch(
                "CREATE TRIGGER block_events BEFORE INSERT ON events
                 BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
            )
            .expect("trigger");
            Self(conn)
        }

        fn release(&self) {
            self.0
                .execute_batch("DROP TRIGGER block_events;")
                .expect("drop trigger");
        }

        /// Lets every insert through except of a row titled `title`, which
        /// fails the whole write it is part of.
        fn narrow_to(&self, title: &str) {
            self.0
                .execute_batch(&format!(
                    "DROP TRIGGER block_events;
                     CREATE TRIGGER block_events BEFORE INSERT ON events
                     WHEN NEW.title = '{title}'
                     BEGIN SELECT RAISE(ABORT, 'blocked'); END;"
                ))
                .expect("narrow trigger");
        }
    }

    #[tokio::test]
    async fn shutdown_writes_the_drafts_still_queued() {
        let fixture = Fixture::open().await;
        let (sink, drafts) = EventSink::channel(DRAIN_BATCH * 2 + 8);
        let total = DRAIN_BATCH + 5;
        for index in 0..total {
            assert!(sink.emit(EventDraft {
                ts_unix_ms: 1_000 + index as i64,
                ..draft(EventKind::InstallAdded)
            }));
        }
        let shutdown = CancellationToken::new();
        shutdown.cancel();

        fixture.hub.clone().run(drafts, shutdown).await;

        let stored = fixture
            .hub
            .list(&user("unix:1"), &everything())
            .await
            .expect("list");
        assert_eq!(stored.len(), total);
    }

    /// Titles of every stored event, oldest first; read straight from the
    /// database because `list` caps its page size.
    fn stored_titles(fixture: &Fixture) -> Vec<String> {
        let conn =
            rusqlite::Connection::open(&fixture.temp.store.config().db_path).expect("open reader");
        let mut statement = conn
            .prepare("SELECT title FROM events ORDER BY id")
            .expect("prepare");
        statement
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    fn titled(kind: EventKind, title: &str) -> EventDraft {
        EventDraft {
            title: title.into(),
            ..draft(kind)
        }
    }

    #[tokio::test]
    async fn a_failing_store_still_streams_and_routes_the_records_as_unpersisted() {
        let fixture = Fixture::open().await;
        fixture
            .hub
            .set_settings({
                let mut settings = fixture.hub.settings();
                settings.kinds.insert(
                    EventKind::InstallFailed,
                    KindSetting::new(true, Criticality::Alert),
                );
                settings
            })
            .await
            .expect("settings");
        let _block = WriteBlock::engage(&fixture);
        let mut stream = fixture.hub.subscribe_stream();

        let records = fixture
            .hub
            .record_batch(vec![
                titled(EventKind::InstallFailed, "one"),
                titled(EventKind::InstallAdded, "two"),
            ])
            .await;

        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|record| record.id < 0));
        assert_ne!(records[0].id, records[1].id, "alerts must not share a key");
        assert_eq!(stream.recv().await.expect("streamed").title, "one");
        assert_eq!(stream.recv().await.expect("streamed").title, "two");
        let raised = fixture.alerts.raised();
        assert_eq!(raised.len(), 1);
        assert_eq!(raised[0].name, "one");
        assert_eq!(fixture.hub.pending_depth(), 2);
        assert_eq!(fixture.hub.store_dropped(), 0);
    }

    #[tokio::test]
    async fn the_queue_is_stored_in_order_without_duplicates_after_recovery() {
        let fixture = Fixture::open().await;
        let block = WriteBlock::engage(&fixture);
        let hub = fixture.hub.clone();
        hub.ensure_user(&user("unix:1")).await.expect("user");
        let mut reloads = hub.subscribe_read_changes();
        let mut stream = hub.subscribe_stream();

        hub.record(titled(EventKind::InstallAdded, "a")).await;
        hub.record(titled(EventKind::InstallAdded, "b")).await;
        block.release();
        // Held back by hand: on a slow machine the real delay can pass before the next record.
        hub.pending.lock().retry_at = Some(Instant::now() + Duration::from_secs(3600));
        let newer = hub.record(titled(EventKind::InstallAdded, "c")).await;
        assert!(
            newer.is_some_and(|record| record.id < 0),
            "a newer batch queues behind rows whose retry is not due yet"
        );
        hub.pending.lock().retry_at = Some(Instant::now());

        let shutdown = CancellationToken::new();
        let (sink, drafts) = EventSink::channel(8);
        let run = tokio::spawn(hub.clone().run(drafts, shutdown.clone()));
        tokio::time::timeout(Duration::from_secs(5), async {
            while hub.pending_depth() > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("queue drains once the store recovers");
        assert!(sink.emit(titled(EventKind::InstallAdded, "d")));
        tokio::time::timeout(Duration::from_secs(5), async {
            while stored_titles(&fixture).len() < 4 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("new draft stored");

        assert_eq!(stored_titles(&fixture), ["a", "b", "c", "d"]);
        assert_eq!(reloads.recv().await.expect("reload"), user("unix:1"));
        let mut streamed = Vec::new();
        while streamed.len() < 4 {
            let record = tokio::time::timeout(Duration::from_secs(5), stream.recv())
                .await
                .expect("streamed")
                .expect("open");
            streamed.push(record.title);
        }
        assert_eq!(streamed, ["a", "b", "c", "d"]);
        assert!(stream.try_recv().is_err(), "each record streams once");
        shutdown.cancel();
        run.await.expect("no panic");
    }

    fn keyed(title: &str, ts_unix_ms: i64) -> EventDraft {
        EventDraft {
            ts_unix_ms,
            ..titled(EventKind::InstallFailed, title)
        }
        .with_dedup_key("install:k")
    }

    #[tokio::test]
    async fn repeats_of_a_queued_key_are_dropped_before_they_stream() {
        let fixture = Fixture::open().await;
        fixture
            .hub
            .set_settings({
                let mut settings = fixture.hub.settings();
                settings.kinds.insert(
                    EventKind::InstallFailed,
                    KindSetting::new(true, Criticality::Alert),
                );
                settings
            })
            .await
            .expect("settings");
        let block = WriteBlock::engage(&fixture);
        let hub = fixture.hub.clone();
        let mut stream = hub.subscribe_stream();
        let window = i64::try_from(DEFAULT_DEDUP_WINDOW.as_millis()).expect("window");

        let first = hub
            .record_batch(vec![keyed("one", 1_000), keyed("repeat in batch", 2_000)])
            .await;
        let later = hub.record(keyed("repeat later", 3_000)).await;
        let outside = hub
            .record(keyed("outside window", 1_000 + window + 1))
            .await;

        assert_eq!(first.len(), 1);
        assert!(first[0].id < 0);
        assert_eq!(later, None);
        assert!(outside.is_some_and(|record| record.id < 0));
        assert_eq!(stream.recv().await.expect("streamed").title, "one");
        assert_eq!(
            stream.recv().await.expect("streamed").title,
            "outside window"
        );
        assert!(stream.try_recv().is_err(), "repeats are not streamed");
        let raised: Vec<String> = fixture
            .alerts
            .raised()
            .into_iter()
            .map(|alert| alert.name)
            .collect();
        assert_eq!(raised, ["one", "outside window"]);
        assert_eq!(hub.pending_depth(), 2);

        block.release();
        hub.retry_pending(true).await;
        assert_eq!(stored_titles(&fixture), ["one", "outside window"]);
        assert!(hub.pending.lock().keys.is_empty());
        assert!(
            hub.record(keyed("after recovery", 3_000)).await.is_none(),
            "the store dedups once the queue is written"
        );
    }

    #[test]
    fn queued_keys_leave_the_dedup_set_with_their_rows() {
        let mut queue = PendingQueue::new(600);
        let row = |ts_unix_ms| NewEvent {
            ts_unix_ms,
            dedup_key: Some("k".into()),
            ..EventCodec::new_event(&draft(EventKind::InstallAdded), Criticality::Event)
        };

        let (outcomes, dropped) = queue.push(vec![row(1_000), row(1_500), row(2_000)]);
        assert_eq!(
            outcomes,
            [Persisted::Queued, Persisted::Repeat, Persisted::Queued]
        );
        assert_eq!(dropped, 0);
        assert!(queue.repeats("k", 2_500));
        assert!(!queue.repeats("k", 100), "both queued rows are later");
        queue.remove_oldest(1);
        assert_eq!(queue.keys["k"], [2_000]);
        assert!(!queue.repeats("k", 2_601));
        queue.remove_oldest(1);
        assert!(queue.keys.is_empty());
    }

    #[tokio::test]
    async fn a_partial_flush_does_not_reload_while_rows_are_still_queued() {
        let fixture = Fixture::open().await;
        let hub = fixture.hub.clone();
        hub.ensure_user(&user("unix:1")).await.expect("user");
        let block = WriteBlock::engage(&fixture);
        let mut reloads = hub.subscribe_read_changes();
        let total = RETRY_CHUNK + 10;
        hub.record_batch(
            (0..total)
                .map(|index| titled(EventKind::InstallAdded, &format!("e{index}")))
                .collect(),
        )
        .await;
        assert_eq!(hub.pending_depth(), total);

        block.narrow_to(&format!("e{}", RETRY_CHUNK + 5));
        hub.retry_pending(true).await;
        assert_eq!(stored_titles(&fixture).len(), RETRY_CHUNK);
        assert_eq!(hub.pending_depth(), 10);
        assert!(
            reloads.try_recv().is_err(),
            "a reload now would hide the rows still queued"
        );

        block.release();
        hub.retry_pending(true).await;
        assert_eq!(hub.pending_depth(), 0);
        assert_eq!(stored_titles(&fixture).len(), total);
        assert_eq!(reloads.try_recv().expect("reload"), user("unix:1"));
        assert!(
            reloads.try_recv().is_err(),
            "one reload once the queue is empty"
        );
    }

    #[tokio::test]
    async fn the_retry_delay_doubles_while_the_store_keeps_failing() {
        let fixture = Fixture::open().await;
        let _block = WriteBlock::engage(&fixture);
        let hub = fixture.hub.clone();
        hub.record(draft(EventKind::InstallAdded)).await;
        let first = hub.pending.lock().retry_at.expect("scheduled");
        hub.retry_pending(true).await;
        let second = hub.pending.lock().retry_at.expect("rescheduled");
        let delay = hub.pending.lock().delay;

        assert!(second > first);
        assert_eq!(delay, RETRY_INITIAL_DELAY * 4);
        assert_eq!(hub.pending_depth(), 1);
    }

    #[tokio::test]
    async fn the_queue_drops_its_oldest_rows_past_capacity_and_counts_them() {
        let fixture = Fixture::open().await;
        let block = WriteBlock::engage(&fixture);
        let hub = fixture.hub.clone();
        let extra = 76;
        let drafts: Vec<EventDraft> = (0..PENDING_CAPACITY + extra)
            .map(|index| titled(EventKind::InstallAdded, &format!("e{index}")))
            .collect();

        hub.record_batch(drafts).await;

        assert_eq!(hub.pending_depth(), PENDING_CAPACITY);
        assert_eq!(hub.store_dropped(), extra as u64);
        block.release();
        hub.retry_pending(true).await;
        let titles = stored_titles(&fixture);
        assert_eq!(titles.len(), PENDING_CAPACITY);
        assert_eq!(titles[0], format!("e{extra}"), "the oldest were dropped");
    }

    #[tokio::test]
    async fn a_burst_into_the_sink_with_a_stalled_hub_is_counted_and_recovers() {
        let fixture = Fixture::open().await;
        let capacity = super::super::sink::DEFAULT_EVENT_QUEUE;
        let (sink, drafts) = EventSink::channel(capacity);
        let burst = 10_000;
        for index in 0..burst {
            sink.emit(titled(EventKind::InstallAdded, &format!("b{index}")));
        }
        assert_eq!(sink.dropped(), (burst - capacity) as u64);

        let started = std::time::Instant::now();
        let shutdown = CancellationToken::new();
        let run = tokio::spawn(fixture.hub.clone().run(drafts, shutdown.clone()));
        tokio::time::timeout(Duration::from_secs(30), async {
            while stored_titles(&fixture).len() < capacity {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the queued drafts are all stored");
        eprintln!(
            "burst {burst} into {capacity}: dropped {}, recovered in {:?}",
            sink.dropped(),
            started.elapsed()
        );
        shutdown.cancel();
        run.await.expect("no panic");
    }

    #[tokio::test]
    async fn a_slow_route_neither_stalls_draining_nor_is_lost_at_shutdown() {
        use super::route_lanes::test_support::GatedAlerts;

        const FAILED_RULE: &str = "builtin:events:install_failed";
        const ADDED_RULE: &str = "builtin:events:install_added";
        let temp = crate::runtime::test_support::TempStore::open().await;
        let settings: Arc<dyn SettingsStore> =
            Arc::new(uplink_collectors::service::MemorySettingsStore::default());
        let alerts = Arc::new(GatedAlerts::holding(FAILED_RULE));
        let hub = EventsHub::load(EventsHubDeps::new(
            temp.store.events(),
            settings,
            alerts.clone(),
        ))
        .await
        .expect("load hub");
        hub.set_settings({
            let mut settings = hub.settings();
            for kind in [EventKind::InstallFailed, EventKind::InstallAdded] {
                settings
                    .kinds
                    .insert(kind, KindSetting::new(true, Criticality::Alert));
            }
            settings
        })
        .await
        .expect("settings");
        let mut stream = hub.subscribe_stream();
        let (sink, drafts) = EventSink::channel(DRAIN_BATCH);
        let shutdown = CancellationToken::new();
        let run = tokio::spawn(hub.clone().run(drafts, shutdown.clone()));

        let held = 3;
        let added = 20;
        for index in 0..held {
            assert!(sink.emit(titled(EventKind::InstallFailed, &format!("f{index}"))));
        }
        for index in 0..added {
            assert!(sink.emit(titled(EventKind::InstallAdded, &format!("a{index}"))));
        }
        for _ in 0..held + added {
            tokio::time::timeout(Duration::from_secs(5), stream.recv())
                .await
                .expect("streamed while a route is held")
                .expect("open");
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while alerts.raised_for(ADDED_RULE) < added {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("other kinds route while one is held");
        assert_eq!(alerts.raised_for(FAILED_RULE), 0);

        shutdown.cancel();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!run.is_finished(), "shutdown waits for the held routes");
        alerts.release(held);
        tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .expect("stops once routed")
            .expect("no panic");
        let failed: Vec<String> = alerts
            .raised()
            .into_iter()
            .filter(|alert| alert.rule_id == FAILED_RULE)
            .map(|alert| alert.name)
            .collect();
        assert_eq!(failed, ["f0", "f1", "f2"]);
    }
}
