//! [`StoreMaintenance`]: `uplink-store` rollup and retention jobs on
//! [`MaintenanceSettings`] intervals, stopped by the runtime shutdown token.
//! [`MaintenanceHealth`] reports how those jobs are doing.

use std::collections::BTreeMap;
use std::fmt::{Debug, Display};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use uplink_core::collector::CollectorHealth;
use uplink_core::time::Timestamp;
use uplink_store::rollup::{RollupHold, RollupJob, RollupOutcome};
use uplink_store::Store;

use super::config::{MaintenanceSettings, StorageSettingsCell};
use super::history_clock::{HistoryClock, SystemClock};
use crate::events::service_health::HealthSource;

/// Component name of the store maintenance jobs in health events.
pub const HEALTH_COMPONENT: &str = "agent.store";

/// Consecutive failures of one job after which the store reads as degraded.
pub const FAILURES_DEGRADED: u32 = 3;

const SIZE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Job {
    Rollup,
    Reachability,
    History,
    Retention,
    Events,
    PathHistory,
    NetworkHistory,
}

impl Job {
    pub fn name(self) -> &'static str {
        match self {
            Self::Rollup => "rollup",
            Self::Reachability => "reachability retention",
            Self::History => "history retention",
            Self::Retention => "store retention",
            Self::Events => "event retention",
            Self::PathHistory => "route history retention",
            Self::NetworkHistory => "network history retention",
        }
    }
}

/// What the latest passes of one job achieved.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobHealth {
    pub last_success: Option<Timestamp>,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub last_duration: Duration,
    /// How often the job is meant to run.
    pub interval: Duration,
    /// When the latest pass started.
    pub last_started: Option<Timestamp>,
}

impl JobHealth {
    fn problem(&self, job: Job, compaction: Option<&CompactionWindow>) -> Option<String> {
        if self.consecutive_failures >= FAILURES_DEGRADED {
            let error = self.last_error.as_deref().unwrap_or("unknown error");
            return Some(format!(
                "{} failed {} times in a row ({error})",
                job.name(),
                self.consecutive_failures
            ));
        }
        let waited_for_compaction = compaction.is_some_and(|window| window.overlaps(self));
        (self.last_duration > self.interval && !waited_for_compaction).then(|| {
            format!(
                "{} pass took {} s, over its {} s interval",
                job.name(),
                self.last_duration.as_secs(),
                self.interval.as_secs()
            )
        })
    }
}

/// Database size: pages in use against the file on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreSizes {
    pub live_bytes: Option<u64>,
    pub file_bytes: Option<u64>,
}

/// When the latest database compaction ran. It holds every store write, so a
/// pass that overlapped it is slow by design.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CompactionWindow {
    started: Timestamp,
    /// `None` while it runs.
    ended: Option<Timestamp>,
}

impl CompactionWindow {
    fn overlaps(&self, pass: &JobHealth) -> bool {
        let Some(pass_started) = pass.last_started else {
            return false;
        };
        let pass_ended = pass_started + pass.last_duration;
        pass_ended >= self.started && self.ended.is_none_or(|ended| pass_started <= ended)
    }
}

#[derive(Default)]
struct HealthState {
    jobs: BTreeMap<Job, JobHealth>,
    sizes: StoreSizes,
    compaction: Option<CompactionWindow>,
}

/// Outcome of every maintenance job, read by the service health monitor so a
/// stalled or failing store is reported instead of showing only as file
/// growth or missing rollups. Degraded once a job fails
/// [`FAILURES_DEGRADED`] times in a row or a pass outlasts its interval; the
/// next good pass clears it.
#[derive(Default)]
pub struct MaintenanceHealth {
    state: Mutex<HealthState>,
    rollup: Mutex<Option<(watch::Receiver<RollupOutcome>, Duration)>>,
}

impl MaintenanceHealth {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn watch_rollup(&self, outcome: watch::Receiver<RollupOutcome>, interval: Duration) {
        *self.rollup.lock() = Some((outcome, interval));
    }

    pub fn record(
        &self,
        job: Job,
        interval: Duration,
        at: Timestamp,
        took: Duration,
        result: Result<(), String>,
    ) {
        let mut state = self.state.lock();
        let health = state.jobs.entry(job).or_default();
        health.interval = interval;
        health.last_duration = took;
        health.last_started = Some(at - took);
        match result {
            Ok(()) => {
                health.last_success = Some(at);
                health.consecutive_failures = 0;
                health.last_error = None;
            }
            Err(error) => {
                health.consecutive_failures = health.consecutive_failures.saturating_add(1);
                health.last_error = Some(error);
            }
        }
    }

    pub fn sizes(&self) -> StoreSizes {
        self.state.lock().sizes
    }

    /// Every job's health, the rollup's taken from its own outcome.
    pub fn jobs(&self) -> BTreeMap<Job, JobHealth> {
        let mut jobs = self.state.lock().jobs.clone();
        if let Some((outcome, interval)) = self.rollup.lock().as_ref() {
            let outcome = outcome.borrow();
            if outcome.last_run.is_some() {
                jobs.insert(
                    Job::Rollup,
                    JobHealth {
                        last_success: outcome.last_success,
                        consecutive_failures: outcome.consecutive_failures,
                        last_error: outcome.last_error.clone(),
                        last_duration: outcome.last_duration,
                        interval: *interval,
                        last_started: outcome.last_run,
                    },
                );
            }
        }
        jobs
    }

    /// A database compaction started at `at`. Until it ends, and for every
    /// pass that overlapped it, a pass outlasting its interval is not a
    /// problem: the compaction held the writes it was waiting on.
    pub fn compaction_started(&self, at: Timestamp) {
        self.state.lock().compaction = Some(CompactionWindow {
            started: at,
            ended: None,
        });
    }

    pub fn compaction_ended(&self, at: Timestamp) {
        if let Some(window) = self.state.lock().compaction.as_mut() {
            window.ended = Some(at);
        }
    }

    pub fn health(&self) -> CollectorHealth {
        let compaction = self.state.lock().compaction;
        let problems: Vec<String> = self
            .jobs()
            .into_iter()
            .filter_map(|(job, health)| health.problem(job, compaction.as_ref()))
            .collect();
        if problems.is_empty() {
            return CollectorHealth::Healthy;
        }
        let sizes = self.sizes();
        let mib = |bytes: Option<u64>| {
            bytes.map_or_else(|| "unknown".to_owned(), |b| format!("{} MiB", b >> 20))
        };
        CollectorHealth::Degraded {
            reason: format!(
                "{} (live {}, file {})",
                problems.join("; "),
                mib(sizes.live_bytes),
                mib(sizes.file_bytes)
            ),
        }
    }

    /// Runs one job pass and records its outcome. A failure is logged and
    /// swallowed so the caller carries on with the next job.
    async fn track<T: Debug, E: Display>(
        &self,
        job: Job,
        interval: Duration,
        run: impl Future<Output = Result<T, E>>,
    ) {
        let started = Instant::now();
        let result = run.await;
        let took = started.elapsed();
        let at = uplink_core::time::now();
        match result {
            Ok(stats) => {
                tracing::debug!(?stats, "{} pass complete", job.name());
                self.record(job, interval, at, took, Ok(()));
            }
            Err(err) => {
                tracing::warn!(%err, "{} pass failed", job.name());
                self.record(job, interval, at, took, Err(err.to_string()));
            }
        }
    }

    async fn measure(&self, store: &Store) {
        let file_bytes = tokio::fs::metadata(&store.config().db_path)
            .await
            .ok()
            .map(|meta| meta.len());
        let live = tokio::time::timeout(
            SIZE_PROBE_TIMEOUT,
            store.writer().submit_returning(|tx| {
                let pragma = |name: &str| {
                    tx.query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, i64>(0))
                };
                let used = pragma("page_count")? - pragma("freelist_count")?;
                Ok(u64::try_from(used.max(0) * pragma("page_size")?).unwrap_or(0))
            }),
        )
        .await;
        self.state.lock().sizes = StoreSizes {
            live_bytes: live.ok().and_then(Result::ok),
            file_bytes,
        };
    }
}

impl HealthSource for MaintenanceHealth {
    fn readings(&self) -> Vec<(String, CollectorHealth)> {
        vec![(HEALTH_COMPONENT.to_owned(), self.health())]
    }
}

pub struct StoreMaintenance {
    store: Arc<Store>,
    settings: MaintenanceSettings,
    storage: Arc<StorageSettingsCell>,
    health: Arc<MaintenanceHealth>,
    rollup_hold: RollupHold,
    clock: HistoryClock,
}

impl StoreMaintenance {
    /// Retention windows are read from `storage` on every pass; a change to
    /// it triggers a pass immediately. Create it before collectors store rows
    /// (see [`HistoryClock::new`]).
    pub fn new(
        store: Arc<Store>,
        settings: MaintenanceSettings,
        storage: Arc<StorageSettingsCell>,
    ) -> Self {
        Self {
            store,
            settings,
            storage,
            health: MaintenanceHealth::new(),
            rollup_hold: RollupHold::new(),
            clock: HistoryClock::new(Arc::new(SystemClock)),
        }
    }

    /// Keeps the minute rollup behind the oldest raw sample `hold` reports
    /// as not committed yet.
    pub fn with_rollup_hold(mut self, hold: RollupHold) -> Self {
        self.rollup_hold = hold;
        self
    }

    /// The health of the jobs this runs, for the health monitor.
    pub fn health(&self) -> Arc<MaintenanceHealth> {
        Arc::clone(&self.health)
    }

    pub fn spawn(self, tasks: &mut JoinSet<()>, shutdown: CancellationToken) {
        let rollup_job = RollupJob::new().with_hold(self.rollup_hold);
        self.health
            .watch_rollup(rollup_job.outcome(), self.settings.rollup_interval());
        let rollup = rollup_job.spawn(self.store.writer().clone(), self.settings.rollup_interval());
        let rollup_shutdown = shutdown.clone();
        tasks.spawn(async move {
            rollup_shutdown.cancelled().await;
            rollup.abort();
            let _ = rollup.await;
        });

        let store = self.store;
        let interval = self.settings.retention_interval();
        let storage = self.storage;
        let health = self.health;
        let mut clock = self.clock;
        tasks.spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                    _ = storage.changed() => {}
                }
                retention_pass(&store, &storage, &health, interval, &mut clock).await;
            }
        });
    }
}

/// Every retention runs whatever an earlier one did, so one failing or slow
/// job never keeps the rest from running. All of them prune by the one time
/// `clock` allows.
async fn retention_pass(
    store: &Store,
    storage: &StorageSettingsCell,
    health: &MaintenanceHealth,
    interval: Duration,
    clock: &mut HistoryClock,
) {
    let now = clock.prune_time(store).await;
    let job = storage.retention_job(store.config());
    let events = storage.events_retention();
    // These two run first so the job's vacuum, checkpoint and size cap see the
    // freed pages.
    health
        .track(
            Job::Reachability,
            interval,
            storage
                .reachability_retention()
                .run_once(&store.probes(), now),
        )
        .await;
    health
        .track(
            Job::History,
            interval,
            storage.history_retention().run_once(store.writer(), now),
        )
        .await;
    health
        .track(
            Job::Retention,
            interval,
            job.run_once(store.writer(), &store.config().db_path, now),
        )
        .await;
    health
        .track(Job::Events, interval, events.run_once(&store.events(), now))
        .await;
    health
        .track(
            Job::PathHistory,
            interval,
            storage
                .path_history_retention()
                .run_once(&store.probes(), now),
        )
        .await;
    health
        .track(
            Job::NetworkHistory,
            interval,
            storage
                .network_history_retention()
                .run_once(&store.network(), now),
        )
        .await;
    health.measure(store).await;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uplink_collectors::service::{MemorySettingsStore, SettingsStore};
    use uplink_proto::agent::StorageSettings;

    use super::*;
    use crate::runtime::history_clock::test_support::{trust_real_clock, FakeClock};
    use crate::runtime::test_support::TempStore;

    const HOUR: Duration = Duration::from_secs(3600);
    const HOUR_MS: i64 = 3_600_000;
    const DAY_MS: i64 = 24 * HOUR_MS;
    const TEN_YEARS_MS: i64 = 3_650 * DAY_MS;

    /// One row in every table a pruner deletes from, inside its default window
    /// at `now`. Returns those tables.
    async fn seed_every_table(store: &Store, now: i64) -> Vec<&'static str> {
        let sql = format!(
            "INSERT INTO app_identity (id, exe_path, first_seen_unix_ms, last_seen_unix_ms)
                 VALUES ('a', '/a', {now}, {now});
             INSERT INTO series_metadata (id, pillar, series_name, series_kind, created_at_unix_ms)
                 VALUES (1, 'test', 's', 'gauge', {now} - {DAY_MS});
             INSERT INTO samples_raw VALUES (1, {now} - {HOUR_MS}, 1);
             INSERT INTO rollup_1m VALUES (1, {now} - {DAY_MS}, 1, 1, 1, 1);
             INSERT INTO rollup_1h VALUES (1, {now} - {DAY_MS}, 1, 1, 1, 1);
             INSERT INTO process_apps (id, app_key, label, kind, last_seen_unix_ms)
                 VALUES (900, 'k', 'l', 'app', {now} - {DAY_MS});
             INSERT INTO process_usage_10s VALUES (1, {now} - {HOUR_MS}, 900, 1, 1);
             INSERT INTO process_usage_1m VALUES (1, {now} - {DAY_MS}, 900, 1, 1);
             INSERT INTO process_usage_1h VALUES (1, {now} - {DAY_MS}, 900, 1, 1);
             INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
                 VALUES ({now} - {DAY_MS}, 'k', 0, 't', 's');
             INSERT INTO alerts (rule_id, fired_at_unix_ms, resolved_at_unix_ms, severity)
                 VALUES ('r', {now} - {DAY_MS}, {now} - {DAY_MS}, 'warning');
             INSERT INTO reliability_events
                 (ts_unix_ms, kind, provider, source_record_id, app_name, details_json)
                 VALUES ({now} - {DAY_MS}, 'crash', 'p', 1, 'a', '{{}}');
             INSERT INTO reachability_events (target_id, ts_unix_ms, kind, summary, event_json)
                 VALUES ('t', {now} - {DAY_MS}, 'path_changed', 's', '{{}}');
             INSERT INTO network_flows_1m (app_identity_id, bucket_start_unix_ms, proto)
                 VALUES ('a', {now} - {DAY_MS}, 'tcp');
             INSERT INTO probe_runs (target_id, started_unix_ms, success)
                 VALUES ('t', {now} - {DAY_MS}, 1);
             INSERT INTO actions_log (action_kind, fired_at_unix_ms)
                 VALUES ('k', {now} - {DAY_MS});
             INSERT INTO installs_events (id, ts_unix_ms, change_kind, precision, detected_by,
                                          source, package_key, name)
                 VALUES (1, {now} - {DAY_MS}, 'installed', 'exact', 'd', 's', 'p', 'n'),
                        (2, {now} - {HOUR_MS}, 'updated', 'exact', 'd', 's', 'p', 'n');"
        );
        store
            .writer()
            .submit(move |tx| tx.execute_batch(&sql))
            .await
            .expect("seed");
        vec![
            "series_metadata",
            "samples_raw",
            "rollup_1m",
            "rollup_1h",
            "process_apps",
            "process_usage_10s",
            "process_usage_1m",
            "process_usage_1h",
            "events",
            "alerts",
            "reliability_events",
            "reachability_events",
            "network_flows_1m",
            "probe_runs",
            "actions_log",
            "installs_events",
        ]
    }

    /// Tables of `tables` whose seeded row is gone.
    async fn emptied(store: &Store, tables: &[&'static str]) -> Vec<&'static str> {
        let mut empty = Vec::new();
        for &table in tables {
            // The schema brings a row of its own in `process_apps`, and the
            // latest change of an app is always kept.
            let own = match table {
                "process_apps" => " WHERE id = 900",
                "installs_events" => " WHERE id = 1",
                _ => "",
            };
            let count: i64 = store
                .writer()
                .submit_returning(move |tx| {
                    let sql = format!("SELECT COUNT(*) FROM {table}{own}");
                    tx.query_row(&sql, [], |row| row.get(0))
                })
                .await
                .expect("count");
            if count == 0 {
                empty.push(table);
            }
        }
        empty
    }

    async fn default_cell() -> Arc<StorageSettingsCell> {
        let backing: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        StorageSettingsCell::load(backing).await
    }

    fn at() -> Timestamp {
        uplink_core::time::now()
    }

    #[test]
    fn three_failures_degrade_and_one_success_clears_it() {
        let health = MaintenanceHealth::new();
        let hour = Duration::from_secs(3600);
        let fail = || health.record(Job::Events, hour, at(), Duration::ZERO, Err("disk".into()));
        fail();
        fail();
        assert_eq!(health.health(), CollectorHealth::Healthy);
        fail();
        match health.health() {
            CollectorHealth::Degraded { reason } => {
                assert!(
                    reason.contains("event retention failed 3 times"),
                    "{reason}"
                )
            }
            other => panic!("expected degraded, got {other:?}"),
        }
        health.record(Job::Events, hour, at(), Duration::ZERO, Ok(()));
        assert_eq!(health.health(), CollectorHealth::Healthy);
    }

    #[test]
    fn a_pass_longer_than_its_interval_degrades_until_a_faster_one() {
        let health = MaintenanceHealth::new();
        let hour = Duration::from_secs(3600);
        health.record(
            Job::Retention,
            hour,
            at(),
            hour + Duration::from_secs(1),
            Ok(()),
        );
        assert!(matches!(health.health(), CollectorHealth::Degraded { .. }));
        health.record(Job::Retention, hour, at(), Duration::from_secs(5), Ok(()));
        assert_eq!(health.health(), CollectorHealth::Healthy);
    }

    /// A compaction holds every write, so the passes that waited on it are
    /// slow by design; a slow pass after it, or a failure, still degrades.
    #[test]
    fn a_pass_slowed_by_a_compaction_is_maintenance_not_a_problem() {
        let health = MaintenanceHealth::new();
        let minute = Duration::from_secs(60);
        let slow = Duration::from_secs(300);
        let start = at();
        health.compaction_started(start);
        health.record(Job::Retention, minute, start + slow, slow, Ok(()));
        assert_eq!(health.health(), CollectorHealth::Healthy, "while it runs");

        health.compaction_ended(start + slow);
        assert_eq!(
            health.health(),
            CollectorHealth::Healthy,
            "the pass overlapped it"
        );
        for _ in 0..FAILURES_DEGRADED {
            health.record(
                Job::Events,
                minute,
                start + slow,
                Duration::ZERO,
                Err("disk".into()),
            );
        }
        assert!(matches!(health.health(), CollectorHealth::Degraded { .. }));
        health.record(Job::Events, minute, start + slow, Duration::ZERO, Ok(()));

        let later = start + slow + Duration::from_secs(3600);
        health.record(Job::Retention, minute, later, slow, Ok(()));
        match health.health() {
            CollectorHealth::Degraded { reason } => {
                assert!(
                    reason.contains("store retention pass took 300 s"),
                    "{reason}"
                )
            }
            other => panic!("a slow pass after the compaction degrades, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_failing_retention_does_not_stop_the_later_ones_and_is_recorded() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::probes::ReachabilityEventRow;

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        temp.store
            .probes()
            .record_event(ReachabilityEventRow {
                target_id: "t1".into(),
                ts_unix_ms: ten_days_ago,
                kind: "path_changed".into(),
                summary: "s".into(),
                event_json: "{}".into(),
            })
            .await
            .expect("seed event");
        temp.store
            .writer()
            .submit(|tx| {
                tx.execute("DROP TABLE samples_raw", [])?;
                Ok(())
            })
            .await
            .expect("break the store retention");

        let cell = default_cell().await;
        cell.set(StorageSettings {
            path_history_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        let health = MaintenanceHealth::new();
        trust_real_clock(&temp.store).await;
        let mut clock = HistoryClock::new(Arc::new(SystemClock));
        retention_pass(&temp.store, &cell, &health, HOUR, &mut clock).await;

        let jobs = health.jobs();
        assert_eq!(jobs[&Job::Retention].consecutive_failures, 1);
        assert!(jobs[&Job::Retention].last_error.is_some());
        assert_eq!(jobs[&Job::PathHistory].consecutive_failures, 0);
        assert!(jobs[&Job::NetworkHistory].last_success.is_some());
        let range = TimeRange::new(
            now - time::Duration::days(30),
            now + time::Duration::days(1),
        );
        let left = temp
            .store
            .probes()
            .query_events(None, RowQuery::new(range, 10))
            .expect("query")
            .len();
        assert_eq!(left, 0, "the route history retention still ran");
        let sizes = health.sizes();
        assert!(sizes.file_bytes.is_some_and(|bytes| bytes > 0));
        assert!(sizes.live_bytes.is_some_and(|bytes| bytes > 0));
    }

    #[tokio::test]
    async fn a_start_long_after_the_newest_row_prunes_nothing_by_age_yet() {
        let temp = TempStore::open().await;
        let ten_years_ago =
            (uplink_core::time::now() - time::Duration::days(3650)).unix_timestamp() * 1000;
        temp.store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
                     VALUES (?1, 'k', 0, 't', 's')",
                    [ten_years_ago],
                )
                .map(drop)
            })
            .await
            .expect("seed");
        let mut clock = HistoryClock::new(Arc::new(SystemClock));
        let (cell, health) = (default_cell().await, MaintenanceHealth::new());
        retention_pass(&temp.store, &cell, &health, HOUR, &mut clock).await;
        assert!(emptied(&temp.store, &["events"]).await.is_empty());
    }

    #[tokio::test]
    async fn every_table_survives_a_clock_ten_years_ahead_and_back() {
        let temp = TempStore::open().await;
        let (cell, health) = (default_cell().await, MaintenanceHealth::new());
        let start = uplink_core::time::now_unix_ms();
        let tables = seed_every_table(&temp.store, start).await;
        let clock = FakeClock::at(start);
        let mut history = HistoryClock::new(clock.clone());
        retention_pass(&temp.store, &cell, &health, HOUR, &mut history).await;

        clock.jump(TEN_YEARS_MS);
        for _ in 0..5 {
            retention_pass(&temp.store, &cell, &health, HOUR, &mut history).await;
            clock.run(HOUR_MS);
        }
        assert!(emptied(&temp.store, &tables).await.is_empty(), "ahead");
        let mut history = HistoryClock::new(clock.clone());
        for _ in 0..5 {
            retention_pass(&temp.store, &cell, &health, HOUR, &mut history).await;
            clock.run(HOUR_MS);
        }
        assert!(emptied(&temp.store, &tables).await.is_empty(), "restarted");
        clock.jump(-TEN_YEARS_MS);
        retention_pass(&temp.store, &cell, &health, HOUR, &mut history).await;
        assert!(emptied(&temp.store, &tables).await.is_empty(), "back");
        assert!(health
            .jobs()
            .values()
            .all(|job| job.consecutive_failures == 0));
    }

    #[tokio::test]
    async fn a_real_gap_prunes_every_table_once_the_clock_is_synchronised() {
        let temp = TempStore::open().await;
        let (cell, health) = (default_cell().await, MaintenanceHealth::new());
        let start = uplink_core::time::now_unix_ms();
        let tables = seed_every_table(&temp.store, start).await;
        let clock = FakeClock::at(start + TEN_YEARS_MS);
        clock.set_synchronised(Some(true));
        let mut history = HistoryClock::new(clock.clone());
        retention_pass(&temp.store, &cell, &health, HOUR, &mut history).await;
        assert!(emptied(&temp.store, &tables).await.is_empty());
        clock.run(HOUR_MS);
        retention_pass(&temp.store, &cell, &health, HOUR, &mut history).await;
        assert_eq!(emptied(&temp.store, &tables).await, tables);
    }

    #[tokio::test]
    async fn the_event_row_limit_works_while_the_clock_is_in_doubt() {
        let temp = TempStore::open().await;
        let start = uplink_core::time::now_unix_ms();
        let clock = FakeClock::at(start);
        let mut history = HistoryClock::new(clock.clone());
        history.prune_time(&temp.store).await;
        clock.jump(TEN_YEARS_MS);
        let now = history.prune_time(&temp.store).await;
        assert_eq!(now, Timestamp::UNIX_EPOCH);

        for offset in 0..3 {
            let sql = format!(
                "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
                 VALUES ({start} + {offset}, 'k', 0, 't{offset}', 's')"
            );
            let insert = temp.store.writer().submit(move |tx| tx.execute_batch(&sql));
            insert.await.expect("seed");
        }
        let limit = uplink_store::retention::EventsRetention {
            max_rows: 1,
            ..default_cell().await.events_retention()
        };
        limit
            .run_once(&temp.store.events(), now)
            .await
            .expect("prune");
        let left: String = temp
            .store
            .writer()
            .submit_returning(|tx| {
                tx.query_row("SELECT group_concat(title) FROM events", [], |row| {
                    row.get(0)
                })
            })
            .await
            .expect("read");
        assert_eq!(left, "t2", "the newest row stays");
    }

    #[tokio::test]
    async fn the_rollup_outcome_feeds_the_health() {
        let temp = TempStore::open().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        let maintenance = StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            default_cell().await,
        );
        let health = maintenance.health();
        maintenance.spawn(&mut tasks, shutdown.clone());
        tokio::time::timeout(Duration::from_secs(10), async {
            while !health
                .jobs()
                .get(&Job::Rollup)
                .is_some_and(|rollup| rollup.last_success.is_some())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the first rollup pass is reported");
        assert_eq!(health.health(), CollectorHealth::Healthy);
        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_changed_window_is_applied_without_waiting_for_the_next_pass() {
        let temp = TempStore::open().await;
        let three_hours_ago =
            (uplink_core::time::now() - time::Duration::hours(3)).unix_timestamp() * 1000;
        temp.store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO series_metadata (id, pillar, series_name, series_kind, created_at_unix_ms)
                     VALUES (1, 'test', 'old', 'gauge', 0)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (1, ?1, 1.0)",
                    [three_hours_ago],
                )?;
                Ok(())
            })
            .await
            .expect("seed sample");

        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        // The scheduled interval is an hour, so only the first pass and the
        // settings change can run within this test.
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(temp.sample_values("old"), vec![1.0], "kept under 24 h");

        cell.set(StorageSettings {
            detailed_history_hours: 1,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !temp.sample_values("old").is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_shorter_path_history_window_prunes_promptly() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::probes::ReachabilityEventRow;

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        temp.store
            .probes()
            .record_event(ReachabilityEventRow {
                target_id: "t1".into(),
                ts_unix_ms: ten_days_ago,
                kind: "path_changed".into(),
                summary: "s".into(),
                event_json: "{}".into(),
            })
            .await
            .expect("seed event");
        let remaining = || {
            let range = TimeRange::new(
                now - time::Duration::days(30),
                now + time::Duration::days(1),
            );
            temp.store
                .probes()
                .query_events(None, RowQuery::new(range, 10))
                .expect("query")
                .len()
        };

        trust_real_clock(&temp.store).await;
        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(remaining(), 1, "kept under 90 days");

        cell.set(StorageSettings {
            path_history_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while remaining() != 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_shorter_network_history_window_prunes_promptly() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::network::{FlowKey, FlowRow};

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        let identity = uplink_core::identity::AppIdentity::new("/usr/bin/zed", None, None, now);
        temp.store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("identity");
        temp.store
            .network()
            .accumulate(vec![FlowRow {
                key: FlowKey {
                    app_identity_id: identity.id.clone(),
                    bucket_start_unix_ms: ten_days_ago,
                    proto: "tcp".into(),
                    remote_ip: Some("93.184.216.34".parse().unwrap()),
                    remote_port: Some(443),
                },
                remote_host: None,
                remote_host_source: None,
                bytes_sent: Some(1),
                bytes_recv: Some(1),
                connection_count: 1,
                enrichment: None,
            }])
            .await
            .expect("seed flow");
        let remaining = || {
            let range = TimeRange::new(
                now - time::Duration::days(30),
                now + time::Duration::days(1),
            );
            temp.store
                .network()
                .query_flows(RowQuery::new(range, 10), None)
                .expect("query")
                .len()
        };

        trust_real_clock(&temp.store).await;
        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(remaining(), 1, "kept under 14 days");

        cell.set(StorageSettings {
            network_history_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while remaining() != 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_shorter_probe_detail_window_prunes_promptly() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::probes::{PingSummaryRow, ProbeRunRow};

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        temp.store
            .probes()
            .record_run(ProbeRunRow {
                target_id: "t1".into(),
                started_unix_ms: ten_days_ago,
                finished_unix_ms: ten_days_ago,
                resolved_address: None,
                protocol: "icmp".into(),
                port: None,
                mode: "privileged".into(),
                ping: PingSummaryRow::default(),
                hops: Vec::new(),
                destination_reached: true,
                failure: None,
            })
            .await
            .expect("seed run");
        let remaining = || {
            let range = TimeRange::new(
                now - time::Duration::days(30),
                now + time::Duration::days(1),
            );
            temp.store
                .probes()
                .query_runs("t1", RowQuery::new(range, 10))
                .expect("query")
                .len()
        };

        trust_real_clock(&temp.store).await;
        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(remaining(), 1, "kept under 30 days");

        cell.set(StorageSettings {
            probe_detail_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while remaining() != 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn jobs_stop_on_shutdown() {
        let temp = TempStore::open().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            default_cell().await,
        )
        .spawn(&mut tasks, shutdown.clone());
        assert_eq!(tasks.len(), 2);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(tasks.try_join_next().is_none(), "jobs run until shutdown");

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(joined) = tasks.join_next().await {
                joined.expect("job exits without panicking");
            }
        })
        .await
        .expect("jobs stop promptly");
    }
}
