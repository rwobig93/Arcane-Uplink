//! [`HealthSource`] for the events pipeline: it is degraded while drafts or
//! stored events were lost within the trailing health window.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use uplink_collectors::health_window::{WindowedCounter, HEALTH_WINDOW};
use uplink_core::collector::CollectorHealth;

use super::hub::EventsHub;
use super::service_health::HealthSource;

/// Component name of the events pipeline in health events.
pub const COMPONENT: &str = "agent.events";

const STORE_REASON: &str = "retry queue overflow";
const PENDING_REASON: &str = "events awaiting store";
const QUEUE_REASON: &str = "queue full";

/// Growth of one external lifetime drop total over the health window.
struct DropWatch {
    reason: &'static str,
    total: Box<dyn Fn() -> u64 + Send + Sync>,
    window: Mutex<WindowedCounter>,
}

impl DropWatch {
    fn new(
        reason: &'static str,
        now: Instant,
        total: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Self {
        let baseline = total();
        Self {
            reason,
            window: Mutex::new(WindowedCounter::new(now, baseline)),
            total: Box::new(total),
        }
    }

    fn recent(&self, now: Instant) -> u64 {
        self.window
            .lock()
            .observe(now, (self.total)(), HEALTH_WINDOW)
    }
}

pub struct EventsHealth {
    watches: [DropWatch; 2],
    pending: Box<dyn Fn() -> usize + Send + Sync>,
}

impl EventsHealth {
    /// Watches the hub's retry-queue overflow drops, the rows currently
    /// waiting for the store, and the sink's full-queue drops
    /// ([`super::EventSink::drop_counter`]); drops before this call are not
    /// counted.
    pub fn new(hub: Arc<EventsHub>, queue_drops: Arc<AtomicU64>) -> Self {
        let pending_hub = hub.clone();
        Self::from_totals(
            Instant::now(),
            move || hub.store_dropped(),
            move || queue_drops.load(Ordering::Relaxed),
            move || pending_hub.pending_depth(),
        )
    }

    fn from_totals(
        now: Instant,
        store: impl Fn() -> u64 + Send + Sync + 'static,
        queue: impl Fn() -> u64 + Send + Sync + 'static,
        pending: impl Fn() -> usize + Send + Sync + 'static,
    ) -> Self {
        Self {
            watches: [
                DropWatch::new(STORE_REASON, now, store),
                DropWatch::new(QUEUE_REASON, now, queue),
            ],
            pending: Box::new(pending),
        }
    }

    fn health_at(&self, now: Instant) -> CollectorHealth {
        // Every watch must observe, so the windows stay current.
        let mut lost: Vec<String> = self
            .watches
            .iter()
            .filter_map(|watch| match watch.recent(now) {
                0 => None,
                count => Some(format!("{} ({count})", watch.reason)),
            })
            .collect();
        match (self.pending)() {
            0 => {}
            depth => lost.push(format!("{PENDING_REASON} ({depth})")),
        }
        match lost.is_empty() {
            true => CollectorHealth::Healthy,
            false => CollectorHealth::Degraded {
                reason: lost.join(", "),
            },
        }
    }
}

impl HealthSource for EventsHealth {
    fn readings(&self) -> Vec<(String, CollectorHealth)> {
        vec![(COMPONENT.to_owned(), self.health_at(Instant::now()))]
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn reason(health: CollectorHealth) -> Option<String> {
        match health {
            CollectorHealth::Degraded { reason } => Some(reason),
            _ => None,
        }
    }

    #[test]
    fn drops_degrade_until_the_window_passes() {
        let store = Arc::new(AtomicU64::new(5));
        let queue = Arc::new(AtomicU64::new(0));
        let (s, q) = (store.clone(), queue.clone());
        let start = Instant::now();
        let health = EventsHealth::from_totals(
            start,
            move || s.load(Ordering::Relaxed),
            move || q.load(Ordering::Relaxed),
            || 0,
        );
        let at = |secs| start + Duration::from_secs(secs);

        assert_eq!(health.health_at(at(1)), CollectorHealth::Healthy);
        store.fetch_add(2, Ordering::Relaxed);
        assert_eq!(
            reason(health.health_at(at(10))).as_deref(),
            Some("retry queue overflow (2)")
        );
        assert!(reason(health.health_at(at(20))).is_some());
        assert_eq!(
            health.health_at(at(10) + HEALTH_WINDOW),
            CollectorHealth::Healthy
        );
    }

    #[test]
    fn a_queue_drop_is_reported_with_its_own_reason() {
        let queue = Arc::new(AtomicU64::new(0));
        let q = queue.clone();
        let start = Instant::now();
        let health =
            EventsHealth::from_totals(start, || 0, move || q.load(Ordering::Relaxed), || 0);
        queue.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            reason(health.health_at(start + Duration::from_secs(1))).as_deref(),
            Some("queue full (1)")
        );
    }

    #[test]
    fn every_active_reason_is_listed_with_its_count() {
        let store = Arc::new(AtomicU64::new(0));
        let queue = Arc::new(AtomicU64::new(0));
        let (s, q) = (store.clone(), queue.clone());
        let start = Instant::now();
        let health = EventsHealth::from_totals(
            start,
            move || s.load(Ordering::Relaxed),
            move || q.load(Ordering::Relaxed),
            || 0,
        );
        store.fetch_add(3, Ordering::Relaxed);
        queue.fetch_add(7, Ordering::Relaxed);
        assert_eq!(
            reason(health.health_at(start + Duration::from_secs(1))).as_deref(),
            Some("retry queue overflow (3), queue full (7)")
        );
    }

    #[test]
    fn queued_events_are_listed_with_their_depth_and_clear_when_stored() {
        let depth = Arc::new(AtomicU64::new(12));
        let d = depth.clone();
        let start = Instant::now();
        let health = EventsHealth::from_totals(
            start,
            || 0,
            || 0,
            move || d.load(Ordering::Relaxed) as usize,
        );
        assert_eq!(
            reason(health.health_at(start + Duration::from_secs(1))).as_deref(),
            Some("events awaiting store (12)")
        );
        depth.store(0, Ordering::Relaxed);
        assert_eq!(
            health.health_at(start + Duration::from_secs(2)),
            CollectorHealth::Healthy
        );
    }
    #[test]
    fn readings_name_one_component() {
        let health = EventsHealth::from_totals(Instant::now(), || 0, || 0, || 0);
        let readings = health.readings();
        assert_eq!(readings.len(), 1);
        assert_eq!(readings[0].0, COMPONENT);
        assert_eq!(readings[0].1, CollectorHealth::Healthy);
    }
}
