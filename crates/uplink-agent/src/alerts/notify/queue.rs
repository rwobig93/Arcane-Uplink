//! [`NotificationQueue`]: runs an [`ActionDispatcher`] on a background task so
//! a slow or stuck channel (webhook, SMTP, ntfy) never stalls alert
//! evaluation. Lifecycle rows are still written by the caller before a
//! delivery is queued; only the delivery and its audit row are deferred.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};
use uplink_collectors::health_window::WindowedTally;
use uplink_core::action::Action;

use super::ActionDispatcher;
use crate::alerts::lifecycle::AlertEvent;
use crate::alerts::persistence::ActionsAudit;

/// Deliveries that may wait behind the one in flight before new ones are
/// refused.
pub const DEFAULT_CAPACITY: usize = 256;

const QUEUE_FULL: &str = "notification queue full";
const WORKER_STOPPED: &str = "notification worker stopped";

struct Delivery {
    rule_id: Option<String>,
    app_identity_id: Option<String>,
    event: AlertEvent,
    actions: Vec<Action>,
}

enum Job {
    Deliver(Delivery),
    Flush(oneshot::Sender<()>),
}

/// Bounded, ordered delivery queue in front of an [`ActionDispatcher`].
///
/// Deliveries run one at a time in the order they were queued, so a channel
/// always sees an alert fire before it resolves. The worker task starts on
/// the first delivery and ends when the queue is dropped.
pub struct NotificationQueue<A> {
    dispatcher: Arc<ActionDispatcher<A>>,
    capacity: usize,
    tx: OnceLock<mpsc::Sender<Job>>,
    /// Deliveries refused because the queue was full or the worker stopped.
    skipped: WindowedTally,
    /// Refused deliveries awaiting their aggregated audit rows.
    overflow: Arc<OverflowAudit>,
    overflow_window: Duration,
}

/// Longest dropped deliveries wait before their aggregated audit rows are
/// written.
const OVERFLOW_AUDIT_WINDOW: Duration = Duration::from_secs(30);

#[derive(Hash, PartialEq, Eq)]
struct OverflowKey {
    rule_id: Option<String>,
    app_identity_id: Option<String>,
    channel_id: String,
    reason: &'static str,
}

struct OverflowTally {
    dropped: u64,
    first_unix_ms: i64,
    last_unix_ms: i64,
}

/// Counts refused deliveries per rule, action and reason so the fan-in
/// consumer never writes per overflow. Every dropped action is counted
/// exactly once and reaches `actions_log` in one row per key and window.
#[derive(Default)]
struct OverflowAudit {
    pending: Mutex<HashMap<OverflowKey, OverflowTally>>,
    /// Held from taking pending rows until they are written, so a flush
    /// never returns while an earlier flush still has rows in flight.
    writing: tokio::sync::Mutex<()>,
    /// Set once the queue is flushed for shutdown. Later drops are written
    /// as they happen because a window timer may never fire before exit.
    closing: AtomicBool,
}

impl OverflowAudit {
    fn channel_id(action: &Action) -> &str {
        match action {
            Action::Notify { channel_id } => channel_id,
        }
    }

    /// Adds one dropped action; returns true when it opened a new window.
    fn record(
        &self,
        rule_id: Option<&str>,
        app_identity_id: Option<&str>,
        action: &Action,
        reason: &'static str,
        ts_unix_ms: i64,
    ) -> bool {
        let mut pending = self.pending.lock();
        let opened = pending.is_empty();
        let key = OverflowKey {
            rule_id: rule_id.map(str::to_string),
            app_identity_id: app_identity_id.map(str::to_string),
            channel_id: Self::channel_id(action).to_string(),
            reason,
        };
        let tally = pending.entry(key).or_insert(OverflowTally {
            dropped: 0,
            first_unix_ms: ts_unix_ms,
            last_unix_ms: ts_unix_ms,
        });
        tally.dropped += 1;
        tally.first_unix_ms = tally.first_unix_ms.min(ts_unix_ms);
        tally.last_unix_ms = tally.last_unix_ms.max(ts_unix_ms);
        opened
    }

    /// Writes and clears every pending row.
    async fn flush<A: ActionsAudit>(&self, dispatcher: &ActionDispatcher<A>) {
        let _writing = self.writing.lock().await;
        let drained = std::mem::take(&mut *self.pending.lock());
        if drained.is_empty() {
            return;
        }
        let total: u64 = drained.values().map(|tally| tally.dropped).sum();
        tracing::warn!(
            dropped = total,
            rows = drained.len(),
            "alert notifications were dropped while the queue was full"
        );
        for (key, tally) in drained {
            dispatcher
                .audit_dropped(
                    key.rule_id.as_deref(),
                    key.app_identity_id.as_deref(),
                    &Action::Notify {
                        channel_id: key.channel_id.clone(),
                    },
                    key.reason,
                    tally.dropped,
                    (tally.first_unix_ms, tally.last_unix_ms),
                )
                .await;
        }
    }
}

impl<A: ActionsAudit + 'static> NotificationQueue<A> {
    pub fn new(dispatcher: ActionDispatcher<A>) -> Self {
        Self::with_capacity(dispatcher, DEFAULT_CAPACITY)
    }

    pub fn with_capacity(dispatcher: ActionDispatcher<A>, capacity: usize) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
            capacity: capacity.max(1),
            tx: OnceLock::new(),
            skipped: WindowedTally::new(),
            overflow: Arc::new(OverflowAudit::default()),
            overflow_window: OVERFLOW_AUDIT_WINDOW,
        }
    }

    /// Overrides how long dropped deliveries are aggregated before their
    /// audit rows are written.
    pub fn with_overflow_window(mut self, window: Duration) -> Self {
        self.overflow_window = window;
        self
    }

    /// Queues `actions` for delivery without waiting for them. When the queue
    /// is full they are audited as failed instead, so every action still
    /// leaves an `actions_log` row.
    pub async fn enqueue(
        &self,
        rule_id: Option<&str>,
        app_identity_id: Option<&str>,
        event: &AlertEvent,
        actions: &[Action],
    ) {
        if actions.is_empty() {
            return;
        }
        let delivery = Delivery {
            rule_id: rule_id.map(str::to_string),
            app_identity_id: app_identity_id.map(str::to_string),
            event: event.clone(),
            actions: actions.to_vec(),
        };
        let reason = match self.sender().try_send(Job::Deliver(delivery)) {
            Ok(()) => return,
            Err(TrySendError::Full(_)) => QUEUE_FULL,
            Err(TrySendError::Closed(_)) => WORKER_STOPPED,
        };
        self.skipped.record();
        let mut opened_window = false;
        for action in actions {
            opened_window |=
                self.overflow
                    .record(rule_id, app_identity_id, action, reason, event.ts_unix_ms);
        }
        if reason == WORKER_STOPPED || self.overflow.closing.load(Ordering::Acquire) {
            self.overflow.flush(&self.dispatcher).await;
            return;
        }
        if opened_window {
            // Only the first drop of a window logs and arms the flush; later
            // drops just add to the tally.
            tracing::warn!(
                rule_id = rule_id.unwrap_or_default(),
                alert_id = event.alert_id,
                reason,
                "alert notifications are not being delivered; drops are audited once per window"
            );
            let dispatcher = self.dispatcher.clone();
            let overflow = self.overflow.clone();
            let window = self.overflow_window;
            tokio::spawn(async move {
                tokio::time::sleep(window).await;
                overflow.flush(&dispatcher).await;
            });
        }
    }

    /// Writes any pending overflow audit rows, then waits until every
    /// delivery queued before this call has finished. Meant for shutdown:
    /// from here on dropped deliveries are audited as they happen instead of
    /// once per window.
    pub async fn flush(&self) {
        self.overflow.closing.store(true, Ordering::Release);
        // Audited first so a bounded wait on a stuck worker cannot lose them.
        self.overflow.flush(&self.dispatcher).await;
        if let Some(tx) = self.tx.get() {
            let (done, finished) = oneshot::channel();
            if tx.send(Job::Flush(done)).await.is_ok() {
                let _ = finished.await;
            }
        }
        self.overflow.flush(&self.dispatcher).await;
    }

    /// Deliveries refused within the health window ending at `now`. Reading
    /// never resets the count.
    pub fn recent_skipped(&self, now: Instant) -> u64 {
        self.skipped.recent(now)
    }

    fn sender(&self) -> &mpsc::Sender<Job> {
        self.tx.get_or_init(|| {
            let (tx, rx) = mpsc::channel(self.capacity);
            tokio::spawn(Self::run(self.dispatcher.clone(), rx));
            tx
        })
    }

    async fn run(dispatcher: Arc<ActionDispatcher<A>>, mut jobs: mpsc::Receiver<Job>) {
        while let Some(job) = jobs.recv().await {
            match job {
                Job::Deliver(delivery) => {
                    dispatcher
                        .dispatch(
                            delivery.rule_id.as_deref(),
                            delivery.app_identity_id.as_deref(),
                            &delivery.event,
                            &delivery.actions,
                        )
                        .await;
                }
                Job::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use parking_lot::Mutex;
    use uplink_collectors::health_window::HEALTH_WINDOW;
    use uplink_core::action::ActionOutcome;

    use super::*;
    use crate::alerts::notify::test_support::sample_event;
    use crate::alerts::notify::{ChannelRegistry, Notifier, NotifierError};
    use crate::alerts::test_support::InMemoryPersistence;

    #[derive(Default)]
    struct Recording(Mutex<Vec<i64>>);

    #[async_trait]
    impl Notifier for Recording {
        async fn notify(&self, event: &AlertEvent) -> Result<(), NotifierError> {
            self.0.lock().push(event.alert_id);
            Ok(())
        }
    }

    struct NeverCompletes;

    #[async_trait]
    impl Notifier for NeverCompletes {
        async fn notify(&self, _event: &AlertEvent) -> Result<(), NotifierError> {
            std::future::pending().await
        }
    }

    fn notify(channel_id: &str) -> Vec<Action> {
        vec![Action::Notify {
            channel_id: channel_id.into(),
        }]
    }

    fn event(alert_id: i64) -> AlertEvent {
        AlertEvent {
            alert_id,
            ..sample_event()
        }
    }

    #[tokio::test]
    async fn deliveries_run_in_queue_order_and_flush_waits_for_them() {
        let registry = Arc::new(ChannelRegistry::new());
        let recording = Arc::new(Recording::default());
        registry.insert("rec", recording.clone());
        let audit = Arc::new(InMemoryPersistence::default());
        let queue = NotificationQueue::new(ActionDispatcher::new(registry, audit.clone()));

        for alert_id in 1..=3 {
            queue
                .enqueue(Some("r1"), None, &event(alert_id), &notify("rec"))
                .await;
        }
        queue.flush().await;

        assert_eq!(*recording.0.lock(), vec![1, 2, 3]);
        assert_eq!(audit.audited_actions().len(), 3);
    }

    /// Drop count carried by an aggregated overflow row.
    fn dropped_in(entry: &crate::alerts::persistence::AuditedAction) -> u64 {
        let ActionOutcome::Failed { reason } = &entry.outcome else {
            panic!("overflow rows are failed rows");
        };
        assert!(reason.starts_with(QUEUE_FULL), "{reason}");
        reason
            .split("dropped ")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .and_then(|count| count.parse().ok())
            .expect("reason carries the drop count")
    }

    fn stuck_queue(audit: &Arc<InMemoryPersistence>) -> NotificationQueue<InMemoryPersistence> {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("stuck", Arc::new(NeverCompletes));
        NotificationQueue::with_capacity(ActionDispatcher::new(registry, audit.clone()), 1)
    }

    #[tokio::test]
    async fn overflows_are_counted_without_a_write_per_drop_and_flushed_at_shutdown() {
        let audit = Arc::new(InMemoryPersistence::default());
        let queue = stuck_queue(&audit).with_overflow_window(Duration::from_secs(3600));

        tokio::time::timeout(Duration::from_secs(5), async {
            for alert_id in 1..=1000 {
                queue
                    .enqueue(Some("r1"), None, &event(alert_id), &notify("stuck"))
                    .await;
            }
        })
        .await
        .expect("enqueue never waits on a stuck channel");

        let now = Instant::now();
        let skipped = queue.recent_skipped(now);
        assert!(skipped >= 998);
        assert_eq!(queue.recent_skipped(now), skipped, "reading never resets");
        assert_eq!(queue.recent_skipped(now + HEALTH_WINDOW), 0);
        assert!(
            audit.audited_actions().is_empty(),
            "the consumer must not write per overflow"
        );

        // The stuck worker keeps the queue flush waiting; the overflow rows
        // are still written before it.
        let _ = tokio::time::timeout(Duration::from_millis(100), queue.flush()).await;

        let audited = audit.audited_actions();
        assert_eq!(audited.len(), 1, "one row per rule and channel");
        assert_eq!(dropped_in(&audited[0]), skipped);
        assert_eq!(audited[0].rule_id.as_deref(), Some("r1"));
        let ActionOutcome::Failed { reason } = &audited[0].outcome else {
            unreachable!()
        };
        assert!(reason.contains("last 1000"), "{reason}");
        assert_eq!(audited[0].dispatched_unix_ms, 1_000);
    }

    #[tokio::test(start_paused = true)]
    async fn overflow_rows_close_with_each_window_and_their_counts_stay_exact() {
        let audit = Arc::new(InMemoryPersistence::default());
        let queue = stuck_queue(&audit).with_overflow_window(Duration::from_millis(100));

        for alert_id in 1..=1000 {
            queue
                .enqueue(Some("r1"), None, &event(alert_id), &notify("stuck"))
                .await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;

        let skipped = queue.recent_skipped(Instant::now());
        let audited = audit.audited_actions();
        assert!(audited.len() > 1, "windows close while drops continue");
        assert!(audited.len() < 50, "{} rows", audited.len());
        let total: u64 = audited.iter().map(dropped_in).sum();
        assert_eq!(total, skipped);
        assert!(skipped >= 998);
    }

    /// Audit store that takes `delay` to write each row.
    struct SlowAudit {
        inner: InMemoryPersistence,
        delay: Duration,
    }

    #[async_trait]
    impl ActionsAudit for SlowAudit {
        async fn log_action(
            &self,
            entry: crate::alerts::persistence::AuditedAction,
        ) -> Result<(), crate::alerts::persistence::PersistenceError> {
            tokio::time::sleep(self.delay).await;
            self.inner.log_action(entry).await
        }
    }

    fn overflow_dropped(audited: &[crate::alerts::persistence::AuditedAction]) -> u64 {
        audited
            .iter()
            .filter(|entry| matches!(entry.outcome, ActionOutcome::Failed { .. }))
            .map(dropped_in)
            .sum()
    }

    #[tokio::test(start_paused = true)]
    async fn a_shutdown_flush_waits_for_window_rows_still_being_written() {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("quick", Arc::new(Sleeps(Duration::from_millis(10))));
        let audit = Arc::new(SlowAudit {
            inner: InMemoryPersistence::default(),
            delay: Duration::from_millis(50),
        });
        let queue =
            NotificationQueue::with_capacity(ActionDispatcher::new(registry, audit.clone()), 1)
                .with_overflow_window(Duration::from_millis(100));

        for (alert_id, rule_id) in [(1, "r1"), (2, "r1"), (3, "r2"), (4, "r2")] {
            queue
                .enqueue(Some(rule_id), None, &event(alert_id), &notify("quick"))
                .await;
        }
        let skipped = queue.recent_skipped(Instant::now());
        assert!(skipped >= 2, "{skipped}");

        // The window flush is part way through writing its rows when the
        // shutdown flush starts.
        tokio::time::sleep(Duration::from_millis(120)).await;
        queue.flush().await;

        let audited = audit.inner.audited_actions();
        assert_eq!(overflow_dropped(&audited), skipped);
    }

    #[tokio::test(start_paused = true)]
    async fn drops_after_the_shutdown_flush_are_audited_without_a_window() {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("slow", Arc::new(Sleeps(Duration::from_secs(10))));
        let audit = Arc::new(InMemoryPersistence::default());
        let queue =
            NotificationQueue::with_capacity(ActionDispatcher::new(registry, audit.clone()), 1)
                .with_overflow_window(Duration::from_secs(3600));

        queue.flush().await;
        for alert_id in 1..=3 {
            queue
                .enqueue(Some("r1"), None, &event(alert_id), &notify("slow"))
                .await;
        }

        let skipped = queue.recent_skipped(Instant::now());
        assert!(skipped >= 1, "{skipped}");
        assert_eq!(overflow_dropped(&audit.audited_actions()), skipped);
    }

    struct Sleeps(Duration);

    #[async_trait]
    impl Notifier for Sleeps {
        async fn notify(&self, _event: &AlertEvent) -> Result<(), NotifierError> {
            tokio::time::sleep(self.0).await;
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_channel_does_not_delay_a_fast_one() {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("slow", Arc::new(Sleeps(Duration::from_millis(500))));
        registry.insert("fast", Arc::new(Sleeps(Duration::from_millis(300))));
        let audit = Arc::new(InMemoryPersistence::default());
        let dispatcher = ActionDispatcher::new(registry, audit.clone());
        let actions = [
            Action::Notify {
                channel_id: "slow".into(),
            },
            Action::Notify {
                channel_id: "fast".into(),
            },
        ];

        let started = tokio::time::Instant::now();
        let outcomes = dispatcher
            .dispatch(Some("r1"), None, &sample_event(), &actions)
            .await;

        assert_eq!(outcomes, vec![ActionOutcome::Succeeded; 2]);
        assert!(started.elapsed() < Duration::from_millis(600));
        let audited = audit.audited_actions();
        assert_eq!(
            audited[0].action,
            Action::Notify {
                channel_id: "fast".into()
            },
            "the fast channel is audited before the slow one finishes"
        );
        assert_eq!(audited.len(), 2);
    }

    #[tokio::test]
    async fn empty_action_lists_are_not_queued() {
        let audit = Arc::new(InMemoryPersistence::default());
        let queue = NotificationQueue::new(ActionDispatcher::new(
            Arc::new(ChannelRegistry::new()),
            audit.clone(),
        ));
        queue.enqueue(Some("r1"), None, &sample_event(), &[]).await;
        queue.flush().await;
        assert!(queue.tx.get().is_none());
        assert!(audit.audited_actions().is_empty());
    }
}
