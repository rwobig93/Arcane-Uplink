//! [`LiveSlot`]: the latest [`LiveView`] and who wants its flow rows, shared
//! by the Windows and Linux collectors. A view carries flow rows only while a
//! live stream is open or shortly after a one-shot read; without them it still
//! carries the per-app totals. Readers share the view, they never copy it.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, Notify};
use tokio::time::MissedTickBehavior;
use uplink_proto::network::{Event, LiveView, NetworkCapabilities};
use uplink_proto::query::UnixMs;

/// How long a one-shot live read keeps full views coming, on top of one
/// window so that a long live interval still gets a full view out of it.
const READ_DEMAND_MS: i64 = 5_000;
/// Longest a one-shot live read waits for a full view.
const READ_WAIT: Duration = Duration::from_secs(3);

struct Current {
    view: Arc<LiveView>,
    /// `false` until a real view was published: `view` is a placeholder
    /// before that and must not reach subscribers.
    published: bool,
    /// `false` when the flow rows were skipped because nobody wanted them;
    /// such a view must not be served or pushed.
    full: bool,
}

pub(crate) struct LiveSlot {
    current: Mutex<Current>,
    /// Open live streams.
    subscribers: AtomicUsize,
    /// Unix ms until which a one-shot read keeps full views coming.
    read_until_ms: AtomicI64,
    /// Signalled after every publish.
    notify: Notify,
}

/// Counts as a live subscriber until dropped.
pub(crate) struct LiveSubscription(Arc<LiveSlot>);

impl LiveSubscription {
    pub(crate) fn new(slot: &Arc<LiveSlot>) -> Self {
        slot.subscribers.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(slot))
    }
}

impl Drop for LiveSubscription {
    fn drop(&mut self) {
        self.0.subscribers.fetch_sub(1, Ordering::SeqCst);
    }
}

impl LiveSlot {
    pub(crate) fn new(placeholder: LiveView) -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(Current {
                view: Arc::new(placeholder),
                published: false,
                full: true,
            }),
            subscribers: AtomicUsize::new(0),
            read_until_ms: AtomicI64::new(0),
            notify: Notify::new(),
        })
    }

    fn current(&self) -> MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the next view must carry the flow rows.
    pub(crate) fn wants_rows(&self, now_ms: UnixMs) -> bool {
        self.subscribers.load(Ordering::SeqCst) > 0
            || now_ms < self.read_until_ms.load(Ordering::SeqCst)
    }

    pub(crate) fn publish(&self, view: LiveView, full: bool) {
        *self.current() = Current {
            view: Arc::new(view),
            published: true,
            full,
        };
        self.notify.notify_waiters();
    }

    /// The latest view and whether it carries the flow rows.
    #[cfg(test)]
    pub(crate) fn latest(&self) -> (Arc<LiveView>, bool) {
        let current = self.current();
        (Arc::clone(&current.view), current.full)
    }

    /// Replaces the view's capabilities but keeps its flows and timestamp
    /// (the age of the data).
    #[cfg(target_os = "windows")]
    pub(crate) fn restamp(&self, capabilities: &NetworkCapabilities) {
        Arc::make_mut(&mut self.current().view).capabilities = capabilities.clone();
    }

    /// The latest full view. When flow rows are being skipped, this asks for
    /// them and waits (bounded) for the next publish.
    pub(crate) async fn read(&self, now_ms: UnixMs) -> LiveView {
        let window_ms = i64::from(self.current().view.window_ms);
        self.read_until_ms
            .store(now_ms + READ_DEMAND_MS + window_ms, Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + READ_WAIT;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (view, settled) = {
                let current = self.current();
                (
                    Arc::clone(&current.view),
                    current.full || !current.published,
                )
            };
            if settled {
                return view.as_ref().clone();
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.current().view.as_ref().clone();
            }
        }
    }

    /// The published full view unless it equals the one last sent.
    fn unsent(&self, last_sent: &Option<(UnixMs, NetworkCapabilities)>) -> Option<Arc<LiveView>> {
        let current = self.current();
        let unchanged = last_sent.as_ref().is_some_and(|(ts, capabilities)| {
            *ts == current.view.ts_unix_ms && *capabilities == current.view.capabilities
        });
        (current.published && current.full && !unchanged).then(|| Arc::clone(&current.view))
    }

    /// Streams the view every `period` until the receiver is dropped.
    pub(crate) fn subscribe(self: &Arc<Self>, period: Duration) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::channel(4);
        let subscription = LiveSubscription::new(self);
        tokio::spawn(async move {
            let slot = &subscription.0;
            let mut tick = tokio::time::interval(period);
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            // Sent only when something new was published, so a stalled
            // collector reads as silence, not as fresh data.
            let mut last_sent: Option<(UnixMs, NetworkCapabilities)> = None;
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = tick.tick() => {
                        let Some(view) = slot.unsent(&last_sent) else {
                            continue;
                        };
                        last_sent = Some((view.ts_unix_ms, view.capabilities.clone()));
                        if tx.send(Event::Live(view)).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        rx
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{AppRef, AppTraffic};

    use super::*;

    fn view(ts_unix_ms: UnixMs) -> LiveView {
        LiveView {
            ts_unix_ms,
            window_ms: 1_000,
            apps: vec![AppTraffic {
                app: AppRef {
                    app_identity_id: "app".into(),
                    display_name: "app".into(),
                    exe_path: None,
                    pid: None,
                    services: Vec::new(),
                    systemd_unit: None,
                    system_process: false,
                },
                tx_bps: None,
                rx_bps: None,
                bytes_sent: None,
                bytes_recv: None,
                active_flows: 1,
            }],
            flows: Vec::new(),
            capabilities: NetworkCapabilities::unavailable("test"),
        }
    }

    #[tokio::test]
    async fn a_read_of_a_view_without_rows_waits_for_a_full_one() {
        let slot = LiveSlot::new(view(0));
        slot.publish(view(1), false);
        assert!(!slot.wants_rows(10));
        let reader = tokio::spawn({
            let slot = Arc::clone(&slot);
            async move { slot.read(10).await }
        });
        while !slot.wants_rows(10) {
            tokio::task::yield_now().await;
        }
        assert!(!reader.is_finished());
        assert!(
            slot.wants_rows(10 + READ_DEMAND_MS + 999),
            "the demand outlasts the window"
        );
        slot.publish(view(2), true);
        assert_eq!(reader.await.expect("reader").ts_unix_ms, 2);
    }

    #[tokio::test]
    async fn subscribers_share_one_view_and_count_until_they_drop() {
        let slot = LiveSlot::new(view(0));
        let period = Duration::from_millis(10);
        let (mut first, mut second) = (slot.subscribe(period), slot.subscribe(period));
        assert!(slot.wants_rows(0));
        slot.publish(view(1), true);

        let (Some(Event::Live(a)), Some(Event::Live(b))) =
            (first.recv().await, second.recv().await)
        else {
            panic!("expected live views");
        };
        assert!(Arc::ptr_eq(&a, &b));
        assert!(Arc::ptr_eq(&a, &slot.latest().0));

        drop((first, second));
        tokio::time::timeout(Duration::from_secs(5), async {
            while slot.wants_rows(0) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("dropped streams stop counting");
    }
}
