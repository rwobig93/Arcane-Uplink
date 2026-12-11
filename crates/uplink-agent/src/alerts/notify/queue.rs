//! [`NotificationQueue`]: runs an [`ActionDispatcher`] on a background task so
//! a slow or stuck channel (webhook, SMTP, ntfy) never stalls alert
//! evaluation. Lifecycle rows are still written by the caller before a
//! delivery is queued; only the delivery and its audit row are deferred.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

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
        }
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
        tracing::warn!(
            rule_id = rule_id.unwrap_or_default(),
            alert_id = event.alert_id,
            reason,
            "alert notification not delivered"
        );
        self.dispatcher
            .audit_skipped(rule_id, app_identity_id, event, actions, reason)
            .await;
    }

    /// Waits until every delivery queued before this call has finished.
    pub async fn flush(&self) {
        let Some(tx) = self.tx.get() else {
            return;
        };
        let (done, finished) = oneshot::channel();
        if tx.send(Job::Flush(done)).await.is_ok() {
            let _ = finished.await;
        }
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

    #[tokio::test]
    async fn a_full_queue_audits_the_overflow_as_failed_without_waiting() {
        let registry = Arc::new(ChannelRegistry::new());
        registry.insert("stuck", Arc::new(NeverCompletes));
        let audit = Arc::new(InMemoryPersistence::default());
        let queue =
            NotificationQueue::with_capacity(ActionDispatcher::new(registry, audit.clone()), 1);

        tokio::time::timeout(Duration::from_secs(5), async {
            for alert_id in 1..=3 {
                queue
                    .enqueue(Some("r1"), None, &event(alert_id), &notify("stuck"))
                    .await;
            }
        })
        .await
        .expect("enqueue never waits on a stuck channel");

        let audited = audit.audited_actions();
        assert!(!audited.is_empty());
        assert!(audited.iter().all(|entry| matches!(
            &entry.outcome,
            ActionOutcome::Failed { reason } if reason == QUEUE_FULL
        )));
        let skipped = audited.len() as u64;
        let now = Instant::now();
        assert_eq!(queue.recent_skipped(now), skipped);
        assert_eq!(queue.recent_skipped(now), skipped, "reading never resets");
        assert_eq!(queue.recent_skipped(now + HEALTH_WINDOW), 0);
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
