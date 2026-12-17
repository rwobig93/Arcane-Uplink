//! The [`Collector`] trait every resource/install/network/reachability
//! collector implements, plus the [`CollectorRegistry`] the agent uses to
//! start, stop, restart and report health for all of them uniformly.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Whether a collector is running with elevated OS privileges (agent,
/// Windows service / systemd daemon with capabilities) or in the UI's
/// unprivileged degraded mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivilegeMode {
    /// Running under the privileged agent; full data available.
    Privileged,
    /// Running unprivileged (no agent connected); collector falls back to
    /// best-effort OS APIs (sysinfo, TCP tables, ICMP echo, log readers).
    Degraded,
}

/// Health of a single collector, reported to the UI and used by the alert
/// rules engine to decide whether a data gap is expected.
///
/// Additive, serde-compatible with the pre-change three-variant shape: adding a
/// new variant to an externally-tagged enum does not change how the existing
/// variants serialise, so older `Healthy`/`Degraded`/`Unavailable` payloads
/// still deserialise unchanged (see `legacy_payloads_still_deserialise`
/// below). A peer built before `Starting` or `Unsupported` existed cannot
/// decode them; app and agent ship together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollectorHealth {
    Healthy,
    /// Running (`start()` has returned and the sampling loop exists), but no
    /// tick has completed yet. Distinct from `Degraded` so nothing has to
    /// recognise this transient state by matching a reason string; distinct
    /// from `Unavailable` because the collector *is* running and will
    /// produce data.
    Starting,
    /// Running, but with reduced fidelity because something is wrong. A
    /// shortfall that is permanent by design is `Unsupported` instead.
    Degraded {
        reason: String,
    },
    /// Not running / cannot produce data at all right now.
    Unavailable {
        reason: String,
    },
    /// Running as far as this host allows: part or all of what the collector
    /// covers is not supported here by design (operating system edition,
    /// kernel, agent build, or a host without a system certificate store).
    /// It lasts until the host changes, so it is not a fault: it never counts
    /// as a problem and the service health monitor ignores it. `reason` says
    /// what is missing and why. Faults that happen to last stay `Degraded` or
    /// `Unavailable`.
    Unsupported {
        reason: String,
    },
}

impl CollectorHealth {
    /// [`CollectorHealth::Unsupported`] with `reason`.
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported {
            reason: reason.into(),
        }
    }

    /// Whether this state is a fault worth reporting: `Degraded` or
    /// `Unavailable`. `Starting` is warm-up and `Unsupported` is by design.
    pub fn is_fault(&self) -> bool {
        match self {
            Self::Healthy | Self::Starting | Self::Unsupported { .. } => false,
            Self::Degraded { .. } | Self::Unavailable { .. } => true,
        }
    }
}

/// Error returned by [`Collector::start`] / [`Collector::stop`].
#[derive(Debug, Error)]
pub enum CollectorError {
    #[error("collector '{name}' failed to start: {reason}")]
    StartFailed { name: String, reason: String },
    #[error("collector '{name}' failed to stop: {reason}")]
    StopFailed { name: String, reason: String },
}

/// A single data-collecting component (one per pillar/OS module under
/// `uplink-collectors`). Implementations are expected to spawn their own
/// `tokio` task(s) on [`Collector::start`] and signal them to stop on
/// [`Collector::stop`] (e.g. via a `tokio::sync::watch` or `CancellationToken`
/// held internally) rather than blocking the caller.
#[async_trait::async_trait]
pub trait Collector: Send + Sync {
    /// Stable, human-readable collector name (e.g. `"resources.cpu.windows"`).
    fn name(&self) -> &str;

    /// The privilege mode this collector currently runs under.
    fn privilege_mode(&self) -> PrivilegeMode;

    /// Start collecting. Must be idempotent-safe to call once; calling twice
    /// without an intervening `stop` is a logic error the implementation may
    /// reject via [`CollectorError::StartFailed`].
    async fn start(&self) -> Result<(), CollectorError>;

    /// Stop collecting and release any resources.
    async fn stop(&self) -> Result<(), CollectorError>;

    /// Current health snapshot; safe to call at any time, including before
    /// `start` (implementations should report [`CollectorHealth::Unavailable`]
    /// in that case).
    fn health(&self) -> CollectorHealth;
}

/// Delay between restart attempts: doubles from `initial` up to `max`, and
/// starts over from `initial` once the restarted component has stayed up
/// for `stable_after`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartBackoff {
    initial: Duration,
    max: Duration,
    stable_after: Duration,
    next: Duration,
}

impl RestartBackoff {
    pub const fn new(initial: Duration, max: Duration, stable_after: Duration) -> Self {
        Self {
            initial,
            max,
            stable_after,
            next: initial,
        }
    }

    /// The delay before the next attempt; each call doubles the one after.
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next.min(self.max);
        self.next = delay.saturating_mul(2).min(self.max);
        delay
    }

    pub fn reset(&mut self) {
        self.next = self.initial;
    }

    /// How long a restarted component must stay up before [`Self::reset`].
    pub fn stable_after(&self) -> Duration {
        self.stable_after
    }
}

impl Default for RestartBackoff {
    /// 1 s doubling to 5 min, reset after 5 min up.
    fn default() -> Self {
        Self::new(
            Duration::from_secs(1),
            Duration::from_secs(300),
            Duration::from_secs(300),
        )
    }
}

/// How long one start or stop in a [`CollectorRegistry::supervise`] restart
/// may take before it counts as failed. Generous, because a collector that
/// legitimately needs this long at initial startup (which is not bounded)
/// must still be able to recover on a restart.
pub const RESTART_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// A restart state change from [`CollectorRegistry::supervise`]. Failed
/// retries in between are silent, so each streak reports once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectorRestart {
    /// A collector that failed to start is running again, after `attempts`
    /// restart attempts.
    Recovered { name: String, attempts: u32 },
}

/// The outcome of one [`CollectorRegistry::supervise`] pass.
#[derive(Debug, Default)]
pub struct SupervisionPass {
    pub restarts: Vec<CollectorRestart>,
    /// When the earliest pending restart is due.
    pub next_retry: Option<Instant>,
}

/// Owns the set of active collectors and provides bulk start/stop/health
/// operations. The agent holds one `CollectorRegistry`; the degraded-mode UI
/// holds a smaller one populated only with unprivileged collectors.
///
/// Every start and stop goes through one lifecycle lock that tracks each
/// collector's state, so a collector is only started again after it was
/// stopped (the double-start rule on [`Collector::start`]), including when
/// [`Self::supervise`] restarts it.
#[derive(Default)]
pub struct CollectorRegistry {
    collectors: RwLock<Vec<Arc<dyn Collector>>>,
    lifecycle: tokio::sync::Mutex<Lifecycle>,
    /// Counts [`CollectorRegistry::stop_all`] calls; with `stopping`, lets
    /// `stop_all` cut short a restart in progress instead of waiting for it.
    stop_requests: AtomicU64,
    stopping: Notify,
}

#[derive(Default)]
struct Lifecycle {
    /// Set by `start_all`, cleared by `stop_all`; restarts only happen
    /// while set, so a paused or stopping agent is never restarted.
    wanted: bool,
    /// Index-aligned with `collectors`, grown as collectors are registered.
    slots: Vec<Slot>,
}

impl Lifecycle {
    fn fit(&mut self, len: usize) {
        if self.slots.len() < len {
            self.slots.resize_with(len, Slot::default);
        }
    }
}

#[derive(Default)]
enum SlotState {
    #[default]
    Stopped,
    Running {
        up_since: Instant,
    },
    /// Waiting to be started again. `stopped` is false when the collector
    /// may be half-started and must be stopped before the next start.
    Failed {
        retry_at: Instant,
        stopped: bool,
    },
}

#[derive(Default)]
struct Slot {
    state: SlotState,
    backoff: RestartBackoff,
    /// In a failure streak that was already reported.
    failing: bool,
    attempts: u32,
}

impl Slot {
    /// Stops a possibly half-started collector first, then starts it, each
    /// step bounded by `limit` when given.
    async fn start(
        &mut self,
        collector: &Arc<dyn Collector>,
        limit: Option<Duration>,
    ) -> Result<(), CollectorError> {
        let retry_at = match self.state {
            SlotState::Failed {
                retry_at,
                stopped: false,
            } => {
                if let Err(err) = bounded(collector, Op::Stop, limit).await {
                    self.fail(false);
                    return Err(err);
                }
                retry_at
            }
            SlotState::Failed { retry_at, .. } => retry_at,
            SlotState::Stopped | SlotState::Running { .. } => Instant::now(),
        };
        // Until `start` returns the collector may be half-started, so an
        // attempt cancelled midway leaves it to be stopped first.
        self.state = SlotState::Failed {
            retry_at,
            stopped: false,
        };
        match bounded(collector, Op::Start, limit).await {
            Ok(()) => {
                self.state = SlotState::Running {
                    up_since: Instant::now(),
                };
                Ok(())
            }
            Err(err) => {
                self.fail(false);
                Err(err)
            }
        }
    }

    /// Schedules the next start and returns its delay.
    fn fail(&mut self, stopped: bool) -> Duration {
        self.failing = true;
        let retry_in = self.backoff.next_delay();
        self.state = SlotState::Failed {
            retry_at: Instant::now() + retry_in,
            stopped,
        };
        retry_in
    }

    async fn supervise(&mut self, collector: &Arc<dyn Collector>, out: &mut SupervisionPass) {
        match self.state {
            SlotState::Stopped => {}
            SlotState::Failed { retry_at, .. } if Instant::now() < retry_at => {}
            SlotState::Failed { .. } => {
                self.attempts += 1;
                if self
                    .start(collector, Some(RESTART_ATTEMPT_TIMEOUT))
                    .await
                    .is_ok()
                {
                    self.observe(collector, out);
                }
            }
            SlotState::Running { .. } => self.observe(collector, out),
        }
        if let SlotState::Failed { retry_at, .. } = self.state {
            out.next_retry = Some(out.next_retry.map_or(retry_at, |at| at.min(retry_at)));
        }
    }

    /// Resets the backoff once the collector has stayed up long enough and
    /// ends a failure streak.
    fn observe(&mut self, collector: &Arc<dyn Collector>, out: &mut SupervisionPass) {
        let SlotState::Running { up_since } = self.state else {
            return;
        };
        if up_since.elapsed() >= self.backoff.stable_after() {
            self.backoff.reset();
        }
        if self.failing {
            self.failing = false;
            out.restarts.push(CollectorRestart::Recovered {
                name: collector.name().to_string(),
                attempts: std::mem::take(&mut self.attempts),
            });
        }
    }
}

#[derive(Clone, Copy)]
enum Op {
    Start,
    Stop,
}

/// Runs `start` or `stop` on its own task, so a panic inside it fails that
/// collector instead of unwinding through the registry. Release builds abort
/// on panic, so this only matters where panics unwind (debug and tests).
async fn isolated(collector: &Arc<dyn Collector>, op: Op) -> Result<(), CollectorError> {
    let task = Arc::clone(collector);
    let mut handle = AbortOnDrop(tokio::spawn(async move {
        match op {
            Op::Start => task.start().await,
            Op::Stop => task.stop().await,
        }
    }));
    let joined = (&mut handle.0).await;
    joined.unwrap_or_else(|err| Err(op.error(collector, err.to_string())))
}

/// [`isolated`], failing with a timeout once `limit` has passed.
async fn bounded(
    collector: &Arc<dyn Collector>,
    op: Op,
    limit: Option<Duration>,
) -> Result<(), CollectorError> {
    let Some(limit) = limit else {
        return isolated(collector, op).await;
    };
    tokio::time::timeout(limit, isolated(collector, op))
        .await
        .unwrap_or_else(|_| Err(op.error(collector, format!("timed out after {limit:?}"))))
}

impl Op {
    fn error(self, collector: &Arc<dyn Collector>, reason: String) -> CollectorError {
        let name = collector.name().to_string();
        match self {
            Op::Start => CollectorError::StartFailed { name, reason },
            Op::Stop => CollectorError::StopFailed { name, reason },
        }
    }
}

/// Aborts the task when dropped, so a timed-out or cancelled `start` or
/// `stop` does not keep running alongside the next one.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl CollectorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a collector. Does not start it - call [`Self::start_all`]
    /// (or start collectors individually) afterwards.
    pub fn register(&self, collector: Arc<dyn Collector>) {
        self.collectors.write().push(collector);
    }

    /// Number of registered collectors.
    pub fn len(&self) -> usize {
        self.collectors.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Starts every registered collector that is not already running and
    /// returns every start failure. A collector that failed is restarted
    /// with backoff by [`Self::supervise`].
    pub async fn start_all(&self) -> Vec<CollectorError> {
        let collectors = self.collectors.read().clone();
        let mut lifecycle = self.lifecycle.lock().await;
        lifecycle.wanted = true;
        lifecycle.fit(collectors.len());
        let mut failures = Vec::new();
        for (collector, slot) in collectors.iter().zip(lifecycle.slots.iter_mut()) {
            if matches!(slot.state, SlotState::Running { .. }) {
                continue;
            }
            if let Err(err) = slot.start(collector, None).await {
                failures.push(err);
            }
        }
        failures
    }

    /// Stops every registered collector and any pending restart, returning
    /// the first error encountered (subsequent collectors are still
    /// attempted). A restart in progress is cut short rather than waited
    /// for; its collector is stopped here like the rest.
    pub async fn stop_all(&self) -> Result<(), CollectorError> {
        self.stop_requests.fetch_add(1, Ordering::SeqCst);
        self.stopping.notify_waiters();
        let collectors = self.collectors.read().clone();
        let mut lifecycle = self.lifecycle.lock().await;
        lifecycle.wanted = false;
        lifecycle.fit(collectors.len());
        let mut first_error = None;
        for (collector, slot) in collectors.iter().zip(lifecycle.slots.iter_mut()) {
            let stopped = isolated(collector, Op::Stop).await;
            *slot = Slot::default();
            if let Err(err) = stopped {
                // Not known to be stopped, so the next start stops it first.
                slot.state = SlotState::Failed {
                    retry_at: Instant::now(),
                    stopped: false,
                };
                first_error.get_or_insert(err);
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Restarts every collector whose start failed, once its backoff delay
    /// has passed, and reports each streak's recovery.
    /// Does nothing between [`Self::stop_all`] and the next
    /// [`Self::start_all`]. Call it periodically and at
    /// [`SupervisionPass::next_retry`].
    ///
    /// Each restart step is bounded by [`RESTART_ATTEMPT_TIMEOUT`], and
    /// [`Self::stop_all`] interrupts the pass. Dropping the future midway is
    /// safe: an interrupted start is aborted and its collector is stopped
    /// before the next start, or by `stop_all`.
    pub async fn supervise(&self) -> SupervisionPass {
        // Created before the counter is read, so a racing `stop_all` is seen
        // either by the counter check or by this notification.
        let stopping = self.stopping.notified();
        let stop_requests = self.stop_requests.load(Ordering::SeqCst);
        let collectors = self.collectors.read().clone();
        let mut lifecycle = self.lifecycle.lock().await;
        let mut pass = SupervisionPass::default();
        if !lifecycle.wanted || self.stop_requests.load(Ordering::SeqCst) != stop_requests {
            return pass;
        }
        lifecycle.fit(collectors.len());
        let restarts = async {
            for (collector, slot) in collectors.iter().zip(lifecycle.slots.iter_mut()) {
                slot.supervise(collector, &mut pass).await;
            }
        };
        tokio::select! {
            () = restarts => {}
            () = stopping => {}
        }
        pass
    }

    /// Health of every registered collector, keyed by [`Collector::name`].
    pub fn health_snapshot(&self) -> Vec<(String, CollectorHealth)> {
        self.collectors
            .read()
            .iter()
            .map(|c| (c.name().to_string(), c.health()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    struct MockCollector {
        name: &'static str,
        running: AtomicBool,
    }

    #[async_trait::async_trait]
    impl Collector for MockCollector {
        fn name(&self) -> &str {
            self.name
        }

        fn privilege_mode(&self) -> PrivilegeMode {
            PrivilegeMode::Degraded
        }

        async fn start(&self) -> Result<(), CollectorError> {
            self.running.store(true, Ordering::SeqCst);
            Ok(())
        }

        async fn stop(&self) -> Result<(), CollectorError> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn health(&self) -> CollectorHealth {
            if self.running.load(Ordering::SeqCst) {
                CollectorHealth::Healthy
            } else {
                CollectorHealth::Unavailable {
                    reason: "not started".to_string(),
                }
            }
        }
    }

    #[tokio::test]
    async fn registry_starts_and_reports_health_for_all_collectors() {
        let registry = CollectorRegistry::new();
        registry.register(Arc::new(MockCollector {
            name: "mock.one",
            running: AtomicBool::new(false),
        }));
        registry.register(Arc::new(MockCollector {
            name: "mock.two",
            running: AtomicBool::new(false),
        }));

        assert_eq!(registry.len(), 2);
        assert!(registry.start_all().await.is_empty());

        let snapshot = registry.health_snapshot();
        assert_eq!(snapshot.len(), 2);
        assert!(snapshot
            .iter()
            .all(|(_, health)| *health == CollectorHealth::Healthy));

        registry.stop_all().await.expect("stop_all should succeed");
        let snapshot = registry.health_snapshot();
        assert!(snapshot
            .iter()
            .all(|(_, health)| matches!(health, CollectorHealth::Unavailable { .. })));
    }

    /// Starts half-way before failing or panicking, the way a real collector
    /// that sets its running flag first does, and counts any start that
    /// arrives without a stop since the last one.
    #[derive(Default)]
    struct Flaky {
        failures: AtomicU32,
        panics: AtomicU32,
        hangs: AtomicU32,
        running: AtomicBool,
        starts: AtomicU32,
        double_starts: AtomicU32,
    }

    impl Flaky {
        fn failing(failures: u32) -> Arc<Self> {
            let flaky = Self::default();
            flaky.failures.store(failures, Ordering::SeqCst);
            Arc::new(flaky)
        }
    }

    #[async_trait::async_trait]
    impl Collector for Flaky {
        fn name(&self) -> &str {
            "mock.flaky"
        }

        fn privilege_mode(&self) -> PrivilegeMode {
            PrivilegeMode::Degraded
        }

        async fn start(&self) -> Result<(), CollectorError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.running.swap(true, Ordering::SeqCst) {
                self.double_starts.fetch_add(1, Ordering::SeqCst);
                return Err(CollectorError::StartFailed {
                    name: self.name().into(),
                    reason: "already running".into(),
                });
            }
            if take_one(&self.panics) {
                panic!("start blew up");
            }
            if take_one(&self.failures) {
                return Err(CollectorError::StartFailed {
                    name: self.name().into(),
                    reason: "source not ready".into(),
                });
            }
            if take_one(&self.hangs) {
                std::future::pending::<()>().await;
            }
            Ok(())
        }

        async fn stop(&self) -> Result<(), CollectorError> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn health(&self) -> CollectorHealth {
            CollectorHealth::Healthy
        }
    }

    fn take_one(counter: &AtomicU32) -> bool {
        counter
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
    }

    fn registry_with(collector: Arc<Flaky>) -> CollectorRegistry {
        let registry = CollectorRegistry::new();
        registry.register(collector);
        registry
    }

    async fn advance(secs: u64) {
        tokio::time::advance(Duration::from_secs(secs)).await;
    }

    #[test]
    fn backoff_doubles_up_to_its_cap_and_resets() {
        let mut backoff = RestartBackoff::default();
        let delays: Vec<u64> = (0..12).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_secs(1));
        assert_eq!(backoff.stable_after(), Duration::from_secs(300));
    }

    #[tokio::test(start_paused = true)]
    async fn a_collector_failing_twice_is_restarted_with_backoff_until_it_starts() {
        let flaky = Flaky::failing(2);
        let registry = registry_with(flaky.clone());

        let failures = registry.start_all().await;
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].to_string().contains("source not ready"));

        let pass = registry.supervise().await;
        assert!(pass.restarts.is_empty());
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 1, "retried too early");
        let first_retry = pass.next_retry.expect("a retry is pending");

        advance(1).await;
        assert!(Instant::now() >= first_retry);
        let pass = registry.supervise().await;
        assert!(pass.restarts.is_empty(), "a failed retry is silent");
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 2);

        advance(1).await;
        registry.supervise().await;
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 2, "the delay doubled");

        advance(1).await;
        let pass = registry.supervise().await;
        assert_eq!(
            pass.restarts,
            [CollectorRestart::Recovered {
                name: "mock.flaky".into(),
                attempts: 2
            }]
        );
        assert_eq!(pass.next_retry, None);
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 3);
        assert_eq!(flaky.double_starts.load(Ordering::SeqCst), 0);
        assert_eq!(registry.health_snapshot()[0].1, CollectorHealth::Healthy);
    }

    #[tokio::test(start_paused = true)]
    async fn a_collector_panicking_in_start_is_stopped_and_restarted() {
        let flaky = Arc::new(Flaky::default());
        flaky.panics.store(1, Ordering::SeqCst);
        let registry = registry_with(flaky.clone());

        let failures = registry.start_all().await;
        assert_eq!(failures.len(), 1);
        let CollectorError::StartFailed { reason, .. } = &failures[0] else {
            panic!("{failures:?}");
        };
        assert!(reason.contains("panic"), "{reason}");

        advance(1).await;
        let pass = registry.supervise().await;
        assert!(matches!(
            pass.restarts[..],
            [CollectorRestart::Recovered { attempts: 1, .. }]
        ));
        assert_eq!(flaky.double_starts.load(Ordering::SeqCst), 0);
        assert!(flaky.running.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_all_cancels_pending_restarts_and_start_all_skips_running_collectors() {
        let flaky = Flaky::failing(1);
        let registry = registry_with(flaky.clone());
        assert_eq!(registry.start_all().await.len(), 1);

        registry.stop_all().await.expect("stop_all");
        advance(600).await;
        let pass = registry.supervise().await;
        assert!(pass.restarts.is_empty());
        assert_eq!(pass.next_retry, None);
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 1);

        assert!(registry.start_all().await.is_empty());
        assert!(registry.start_all().await.is_empty());
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 2);
        assert_eq!(flaky.double_starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hanging_restart_times_out_and_is_stopped_before_the_next_one() {
        let flaky = Flaky::failing(1);
        flaky.hangs.store(1, Ordering::SeqCst);
        let registry = registry_with(flaky.clone());
        assert_eq!(registry.start_all().await.len(), 1);

        advance(1).await;
        let began = Instant::now();
        let pass = registry.supervise().await;
        assert!(began.elapsed() >= RESTART_ATTEMPT_TIMEOUT);
        assert!(pass.restarts.is_empty());
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 2);
        let retry_at = pass.next_retry.expect("the timed-out start is retried");

        tokio::time::sleep_until(retry_at).await;
        let pass = registry.supervise().await;
        assert!(matches!(
            pass.restarts[..],
            [CollectorRestart::Recovered { attempts: 2, .. }]
        ));
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 3);
        assert_eq!(flaky.double_starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn stop_all_cuts_short_a_hanging_restart_and_stops_its_collector() {
        let flaky = Flaky::failing(1);
        flaky.hangs.store(1, Ordering::SeqCst);
        let registry = Arc::new(registry_with(flaky.clone()));
        assert_eq!(registry.start_all().await.len(), 1);

        advance(1).await;
        let supervising = tokio::spawn({
            let registry = Arc::clone(&registry);
            async move { registry.supervise().await }
        });
        while flaky.starts.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }

        let began = Instant::now();
        registry.stop_all().await.expect("stop_all");
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "waited for the retry"
        );
        supervising.await.expect("supervise");
        assert!(!flaky.running.load(Ordering::SeqCst));

        assert!(registry.start_all().await.is_empty());
        assert_eq!(flaky.double_starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_restart_leaves_its_collector_to_be_stopped_first() {
        let flaky = Flaky::failing(1);
        flaky.hangs.store(1, Ordering::SeqCst);
        let registry = registry_with(flaky.clone());
        assert_eq!(registry.start_all().await.len(), 1);

        advance(1).await;
        let cut_short = tokio::time::timeout(Duration::from_secs(1), registry.supervise()).await;
        assert!(cut_short.is_err());
        assert_eq!(flaky.starts.load(Ordering::SeqCst), 2);

        let pass = registry.supervise().await;
        assert!(matches!(
            pass.restarts[..],
            [CollectorRestart::Recovered { attempts: 2, .. }]
        ));
        assert_eq!(flaky.double_starts.load(Ordering::SeqCst), 0);
    }

    /// Adding `Starting` must not change how the three original
    /// variants serialise: an externally tagged enum's existing variants are
    /// unaffected by a new unit variant, so payloads written before this
    /// variant existed still deserialise. `Starting` itself round-trips too.
    #[test]
    fn legacy_payloads_still_deserialise() {
        assert_eq!(
            serde_json::from_str::<CollectorHealth>("\"Healthy\"").unwrap(),
            CollectorHealth::Healthy
        );
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(
                r#"{"Degraded":{"reason":"connections only"}}"#
            )
            .unwrap(),
            CollectorHealth::Degraded {
                reason: "connections only".to_string()
            }
        );
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(r#"{"Unavailable":{"reason":"not started"}}"#)
                .unwrap(),
            CollectorHealth::Unavailable {
                reason: "not started".to_string()
            }
        );

        let starting = serde_json::to_string(&CollectorHealth::Starting).unwrap();
        assert_eq!(starting, "\"Starting\"");
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(&starting).unwrap(),
            CollectorHealth::Starting
        );

        let unsupported = CollectorHealth::unsupported("no eBPF on this kernel");
        let encoded = serde_json::to_string(&unsupported).unwrap();
        assert_eq!(
            encoded,
            r#"{"Unsupported":{"reason":"no eBPF on this kernel"}}"#
        );
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(&encoded).unwrap(),
            unsupported
        );
    }

    #[test]
    fn only_degraded_and_unavailable_are_faults() {
        assert!(!CollectorHealth::Healthy.is_fault());
        assert!(!CollectorHealth::Starting.is_fault());
        assert!(!CollectorHealth::unsupported("by design").is_fault());
        assert!(CollectorHealth::Degraded {
            reason: "store refused the batch".into()
        }
        .is_fault());
        assert!(CollectorHealth::Unavailable {
            reason: "no source".into()
        }
        .is_fault());
    }

    /// Repo-wide belt-and-braces guard alongside the compile-time one: every
    /// `match`/`matches!` on `CollectorHealth` in this codebase is exhaustive
    /// or lists variants explicitly, so a forgotten arm fails the build
    /// (see `resources/service.rs::set_health` and `xtask`'s
    /// `smoke_pending`). This test additionally proves nothing in the repo
    /// went back to recognising collector startup by matching a reason
    /// string - the old `STARTING_REASON` constant/value this variant
    /// replaced.
    #[test]
    fn nothing_in_the_repo_matches_startup_by_reason_string() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("uplink-core lives at <repo>/crates/uplink-core");

        // `old_reason_text` is this needle itself, so this test's own file
        // (which legitimately contains it, right here) is excluded below by
        // path rather than by obscuring the literal.
        let old_constant_name = "STARTING_REASON";
        let old_reason_text = "starting: no sample recorded yet";
        let this_file = std::path::Path::new(file!());

        let mut offenders = Vec::new();
        scan_for_needles(
            repo_root,
            &[old_constant_name, old_reason_text],
            this_file,
            &mut offenders,
        );
        assert!(
            offenders.is_empty(),
            "found the old startup reason-string marker in: {offenders:?}"
        );
    }

    fn scan_for_needles(
        dir: &std::path::Path,
        needles: &[&str],
        this_file: &std::path::Path,
        offenders: &mut Vec<String>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if path.is_dir() {
                if matches!(
                    file_name.as_ref(),
                    "target" | "node_modules" | ".git" | "dist" | "build"
                ) {
                    continue;
                }
                scan_for_needles(&path, needles, this_file, offenders);
                continue;
            }
            if path.ends_with(this_file) {
                continue;
            }
            let is_source = matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rs") | Some("ts") | Some("tsx")
            );
            if !is_source {
                continue;
            }
            if let Ok(contents) = std::fs::read_to_string(&path) {
                if needles.iter().any(|needle| contents.contains(needle)) {
                    offenders.push(path.display().to_string());
                }
            }
        }
    }
}
