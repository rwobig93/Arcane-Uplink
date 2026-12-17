//! [`RouteLanes`]: routes recorded events off the hub's drain loop.
//!
//! Each event kind has its own lane, a worker task fed by a bounded queue,
//! so a slow route (a built-in alert waiting on the alerts store or a
//! notifier) only holds up later events of the same kind. Within a kind,
//! records are routed one at a time in dispatch order, so the built-in
//! alerts for a kind are raised in event order; kinds are not ordered
//! against each other. A full lane makes the dispatcher wait instead of
//! dropping, so no recorded event misses its route.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uplink_proto::events::EventRecord;

use super::super::routing::EventRouter;

/// Records waiting on one lane before dispatching waits for room.
pub(super) const LANE_CAPACITY: usize = 256;
/// Kinds with a lane of their own; any further kinds share one lane. Kinds
/// are a small closed set apart from ids from newer sources, so this only
/// bounds the worker count against unexpected input.
const MAX_LANES: usize = 64;

struct RouteJob {
    record: EventRecord,
    routed: oneshot::Sender<()>,
}

struct Lane {
    jobs: mpsc::Sender<RouteJob>,
    worker: JoinHandle<()>,
}

impl Lane {
    fn spawn(router: &Arc<EventRouter>) -> Self {
        let (jobs, queued) = mpsc::channel(LANE_CAPACITY);
        let worker = tokio::spawn(Self::work(router.clone(), queued));
        Self { jobs, worker }
    }

    async fn work(router: Arc<EventRouter>, mut queued: mpsc::Receiver<RouteJob>) {
        while let Some(job) = queued.recv().await {
            router.route(&job.record).await;
            let _ = job.routed.send(());
        }
    }
}

#[derive(Default)]
struct Lanes {
    by_kind: HashMap<String, Lane>,
    shared: Option<Lane>,
}

impl Lanes {
    /// The queue for `kind`, starting a lane when it has none or its worker
    /// has stopped.
    fn jobs(&mut self, kind: &str, router: &Arc<EventRouter>) -> mpsc::Sender<RouteJob> {
        let lane = if self.by_kind.contains_key(kind) || self.by_kind.len() < MAX_LANES {
            self.by_kind
                .entry(kind.to_owned())
                .or_insert_with(|| Lane::spawn(router))
        } else {
            self.shared.get_or_insert_with(|| Lane::spawn(router))
        };
        if lane.jobs.is_closed() {
            *lane = Lane::spawn(router);
        }
        lane.jobs.clone()
    }

    fn take_all(&mut self) -> Vec<Lane> {
        let mut lanes: Vec<Lane> = self.by_kind.drain().map(|(_, lane)| lane).collect();
        lanes.extend(self.shared.take());
        lanes
    }
}

/// Per-kind route workers in front of an [`EventRouter`].
pub(super) struct RouteLanes {
    router: Arc<EventRouter>,
    lanes: Mutex<Lanes>,
}

impl RouteLanes {
    pub(super) fn new(router: EventRouter) -> Self {
        Self {
            router: Arc::new(router),
            lanes: Mutex::new(Lanes::default()),
        }
    }

    /// Queues `record` on its kind's lane, waiting only while that lane is
    /// full. The returned receiver resolves once the record is routed.
    pub(super) async fn dispatch(&self, record: EventRecord) -> oneshot::Receiver<()> {
        let (routed, done) = oneshot::channel();
        let kind = record.kind.id();
        let id = record.id;
        let mut job = RouteJob { record, routed };
        // A second attempt covers a worker that stopped between taking its
        // queue and sending; a fresh lane replaces it.
        for _ in 0..2 {
            let jobs = self.lanes.lock().jobs(&kind, &self.router);
            match jobs.send(job).await {
                Ok(()) => return done,
                Err(mpsc::error::SendError(returned)) => job = returned,
            }
        }
        tracing::warn!(kind = %kind, id, "event route lane stopped, event not routed");
        done
    }

    /// Closes every lane and waits for the records already queued to be
    /// routed. A later dispatch starts new lanes.
    pub(super) async fn drain(&self) {
        let lanes = self.lanes.lock().take_all();
        for lane in lanes {
            drop(lane.jobs);
            if let Err(err) = lane.worker.await {
                tracing::warn!(%err, "event route lane failed");
            }
        }
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use async_trait::async_trait;
    use tokio::sync::Semaphore;

    use super::super::super::routing::BuiltinAlerts;
    use crate::alerts::BuiltinAlert;

    /// Records built-in alerts; those of `held_rule` wait for a permit from
    /// [`Self::release`] first.
    pub(crate) struct GatedAlerts {
        held_rule: String,
        gate: Semaphore,
        raised: parking_lot::Mutex<Vec<BuiltinAlert>>,
    }

    impl GatedAlerts {
        pub(crate) fn holding(held_rule: &str) -> Self {
            Self {
                held_rule: held_rule.into(),
                gate: Semaphore::new(0),
                raised: parking_lot::Mutex::new(Vec::new()),
            }
        }

        pub(crate) fn release(&self, count: usize) {
            self.gate.add_permits(count);
        }

        pub(crate) fn raised(&self) -> Vec<BuiltinAlert> {
            self.raised.lock().clone()
        }

        pub(crate) fn raised_for(&self, rule_id: &str) -> usize {
            self.raised
                .lock()
                .iter()
                .filter(|alert| alert.rule_id == rule_id)
                .count()
        }
    }

    #[async_trait]
    impl BuiltinAlerts for GatedAlerts {
        async fn raise_builtin(&self, alert: BuiltinAlert) {
            if alert.rule_id == self.held_rule {
                self.gate.acquire().await.expect("gate open").forget();
            }
            self.raised.lock().push(alert);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use uplink_proto::events::{Criticality, EventKind};

    use super::super::super::routing::BuiltinAlerts;
    use super::test_support::GatedAlerts;
    use super::*;
    use crate::alerts::BuiltinAlert;

    const FAILED_RULE: &str = "builtin:events:install_failed";

    fn alert(kind: EventKind, id: i64) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: 1_000,
            kind,
            criticality: Criticality::Alert,
            title: "Title".into(),
            summary: "Summary".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        }
    }

    fn lanes(alerts: Arc<dyn BuiltinAlerts>) -> RouteLanes {
        RouteLanes::new(EventRouter::new(alerts))
    }

    #[tokio::test]
    async fn a_slow_kind_does_not_delay_other_kinds() {
        let alerts = Arc::new(GatedAlerts::holding(FAILED_RULE));
        let lanes = lanes(alerts.clone());

        let mut slow = lanes.dispatch(alert(EventKind::InstallFailed, 1)).await;
        let fast = lanes.dispatch(alert(EventKind::InstallAdded, 2)).await;
        tokio::time::timeout(Duration::from_secs(5), fast)
            .await
            .expect("routed while the other kind is held")
            .expect("acknowledged");
        assert!(slow.try_recv().is_err(), "the held kind is still routing");
        assert_eq!(alerts.raised_for(FAILED_RULE), 0);

        alerts.release(1);
        tokio::time::timeout(Duration::from_secs(5), slow)
            .await
            .expect("routed once released")
            .expect("acknowledged");
        assert_eq!(alerts.raised().len(), 2);
    }

    /// Yields a varying number of times per alert so lanes interleave.
    struct JitteryAlerts(parking_lot::Mutex<Vec<BuiltinAlert>>);

    #[async_trait]
    impl BuiltinAlerts for JitteryAlerts {
        async fn raise_builtin(&self, alert: BuiltinAlert) {
            let id: u64 = alert.details["event_id"].parse().expect("event id");
            for _ in 0..id % 4 {
                tokio::task::yield_now().await;
            }
            self.0.lock().push(alert);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn each_kind_routes_in_dispatch_order_under_load() {
        let alerts = Arc::new(JitteryAlerts(parking_lot::Mutex::new(Vec::new())));
        let lanes = lanes(alerts.clone());
        let kinds = [
            EventKind::InstallAdded,
            EventKind::InstallRemoved,
            EventKind::InstallFailed,
        ];
        let per_kind = LANE_CAPACITY + 50;
        for index in 0..per_kind * kinds.len() {
            let kind = kinds[index % kinds.len()].clone();
            drop(lanes.dispatch(alert(kind, index as i64 + 1)).await);
        }
        lanes.drain().await;

        let raised = alerts.0.lock().clone();
        assert_eq!(raised.len(), per_kind * kinds.len());
        for kind in &kinds {
            let rule = format!("builtin:events:{}", kind.id());
            let ids: Vec<i64> = raised
                .iter()
                .filter(|alert| alert.rule_id == rule)
                .map(|alert| alert.details["event_id"].parse().expect("event id"))
                .collect();
            assert_eq!(ids.len(), per_kind, "{rule}");
            assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{rule}");
        }
    }

    #[tokio::test]
    async fn drain_waits_for_every_queued_route() {
        let alerts = Arc::new(GatedAlerts::holding(FAILED_RULE));
        let lanes = lanes(alerts.clone());
        for id in 1..=5 {
            drop(lanes.dispatch(alert(EventKind::InstallFailed, id)).await);
        }
        let release = {
            let alerts = alerts.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                alerts.release(5);
            })
        };

        tokio::time::timeout(Duration::from_secs(5), lanes.drain())
            .await
            .expect("drains once released");
        assert_eq!(alerts.raised_for(FAILED_RULE), 5);
        release.await.expect("released");

        let after = lanes.dispatch(alert(EventKind::InstallAdded, 6)).await;
        after.await.expect("a new lane routes after a drain");
    }
}
