use std::sync::atomic::Ordering;

use tokio::sync::Semaphore;
use uplink_proto::network::{ActivityEvent, Direction};

use super::*;
use crate::network::common::test_store::TestStore;
use crate::network::common::{FlowActivity, FlowKey};
use crate::network::windows::process::ProcessInfoProvider;
use crate::network::windows::services::ServiceMap;

/// Every pid is a distinct, readable executable.
struct FakeProcesses;

impl ProcessInfoProvider for FakeProcesses {
    fn start_time_ticks(&self, _pid: u32) -> Option<u64> {
        None
    }

    fn image_path(&self, pid: u32) -> Option<String> {
        Some(format!(r"C:\apps\app{pid}.exe"))
    }
}

/// A pump running without ETW or a flow source; the test feeds `flows`.
struct Harness {
    inner: Arc<Inner>,
    flows: mpsc::Sender<FlowEvent>,
    stop: watch::Sender<bool>,
    pump: JoinHandle<()>,
    report: Arc<PersistReport>,
}

impl Harness {
    fn start(store: Arc<TestStore>, flow_capacity: usize, queue_capacity: usize) -> Self {
        Self::start_with_cap(store, flow_capacity, queue_capacity, HeldRowCap::default())
    }

    fn start_with_cap(
        store: Arc<TestStore>,
        flow_capacity: usize,
        queue_capacity: usize,
        held_cap: HeldRowCap,
    ) -> Self {
        let ctx = PillarBuildContext::in_memory(PrivilegeMode::Degraded);
        let monitor = WindowsNetworkMonitor::new(
            &ctx,
            Arc::clone(&store) as Arc<dyn FlowPersistence>,
            MonitorOptions {
                resolve_signers: false,
                ..MonitorOptions::default()
            },
        );
        let inner = Arc::clone(&monitor.inner);
        *write(&inner.settings) = normalize_settings(NetworkSettings {
            live_interval_ms: MIN_LIVE_INTERVAL_MS,
            rollup_interval_secs: 1,
            ..NetworkSettings::default()
        });
        let capabilities =
            TableFlowSource::new("test source", Duration::from_secs(1)).capabilities();
        inner.set_capabilities(capabilities, None);
        let (flow_tx, flow_rx) = mpsc::channel(flow_capacity);
        let (dns_tx, dns_rx) = mpsc::channel(4);
        let (stop_tx, stop_rx) = watch::channel(false);
        let attributor = AppAttributor::new(
            Box::new(FakeProcesses),
            Box::new(|| Ok(ServiceMap::default())),
            None,
        );
        let queue = PersistQueue::spawn(store, queue_capacity);
        let report = queue.report();
        let mut pump = Pump::new(
            Arc::clone(&inner),
            attributor,
            Vec::new(),
            Vec::new(),
            false,
            queue,
            (flow_tx.clone(), dns_tx),
        );
        pump.held_cap = held_cap;
        Self {
            inner,
            flows: flow_tx,
            stop: stop_tx,
            pump: tokio::spawn(pump.run(flow_rx, dns_rx, stop_rx)),
            report,
        }
    }

    /// Sends `event`, retrying while the channel is full; panics once
    /// `deadline` passes, which means the pump stopped draining.
    async fn send(&self, event: FlowEvent, deadline: Instant) {
        let mut event = event;
        loop {
            match self.flows.try_send(event) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Full(back)) => {
                    assert!(
                        Instant::now() < deadline,
                        "the pump stopped draining its flow channel"
                    );
                    event = back;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => panic!("pump gone"),
            }
        }
    }

    fn note(&self) -> String {
        read(&self.inner.state).note.clone().unwrap_or_default()
    }

    fn live_ts(&self) -> UnixMs {
        read(&self.inner.state).live.ts_unix_ms
    }

    async fn stop(self) {
        self.stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(20), self.pump)
            .await
            .expect("pump stops")
            .unwrap();
    }
}

/// One connection by `pid`, in a bucket that is already complete so the
/// next rollup tick writes it.
fn connection(pid: u32) -> FlowEvent {
    connection_at(pid, 443, unix_now_ms() - 120_000)
}

/// One connection by `pid` to `port` at `ts_unix_ms`.
fn connection_at(pid: u32, port: u16, ts_unix_ms: UnixMs) -> FlowEvent {
    FlowEvent {
        key: FlowKey {
            process: ProcessKey {
                pid,
                start_time_ticks: 0,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote_ip: IpAddr::from([10, 0, 0, 1]),
            remote_port: port,
        },
        activity: FlowActivity::Connected,
        ts_unix_ms,
    }
}

async fn wait_until(mut done: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

/// The store writes run off the drain path: while every store call is
/// blocked the pump keeps taking events and publishing views, the queue
/// backs up into held data, and everything lands in order once the
/// store moves again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_store_does_not_stop_the_pump_draining() {
    const FLOW_CAPACITY: usize = 64;
    const APPS: u32 = 8;
    let gate = Arc::new(Semaphore::new(0));
    let store = Arc::new(TestStore::gated(Arc::clone(&gate)));
    let harness = Harness::start(Arc::clone(&store), FLOW_CAPACITY, 2);
    let deadline = Instant::now() + Duration::from_secs(15);

    // The first attribution run creates an identity whose write blocks.
    harness.send(connection(1_000), deadline).await;
    let mut sent = 1u64;
    assert!(
        wait_until(
            || store.entered.load(Ordering::SeqCst) > 0,
            Duration::from_secs(10)
        )
        .await,
        "an identity write reaches the store"
    );

    // Far more than the flow channel holds: a pump waiting on the store
    // would leave the channel full and `send` would time out.
    for i in 0..FLOW_CAPACITY * 32 {
        harness
            .send(connection(1_000 + i as u32 % APPS), deadline)
            .await;
        sent += 1;
    }
    let blocked_at = harness.live_ts();
    let mut backlog = false;
    while !backlog && Instant::now() < deadline {
        harness
            .send(connection(1_000 + sent as u32 % APPS), deadline)
            .await;
        sent += 1;
        tokio::time::sleep(Duration::from_millis(100)).await;
        backlog = harness.note().contains("persistence backlog: ");
    }
    assert!(backlog, "deferrals surface as a note: {:?}", harness.note());
    assert!(harness
        .note()
        .contains("writes deferred in the last 10 min"));
    assert!(
        harness.live_ts() > blocked_at,
        "live view kept advancing while the store was blocked"
    );
    assert!(store.log().is_empty(), "nothing commits while gated");

    gate.add_permits(1);
    harness.stop().await;

    let log = store.log();
    let rows = store.rows.lock().unwrap().clone();
    let connections: u64 = rows.iter().map(|row| row.connection_count).sum();
    assert_eq!(connections, sent, "every connection lands exactly once");
    let mut committed = HashSet::new();
    for entry in &log {
        if let Some(id) = entry.strip_prefix("id:") {
            committed.insert(id.to_string());
        } else if let Some(ids) = entry.strip_prefix("rows:") {
            for id in ids.split(',') {
                assert!(
                    committed.contains(id),
                    "rows for {id} before its identity: {log:?}"
                );
            }
        }
    }
    let apps: HashSet<&str> = rows
        .iter()
        .map(|row| row.app_identity_id.as_str())
        .collect();
    assert_eq!(apps.len(), APPS as usize);
}

/// A store that never returns fills the queue and then the held set;
/// past the cap the oldest buckets go, counted and noted, while the
/// newest stay and still land once the store moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hanging_store_sheds_the_oldest_held_rows_past_the_cap() {
    const CAP: usize = 8;
    const NEWEST: u16 = 4;
    const NEWEST_PORT: u16 = 50_000;
    let gate = Arc::new(Semaphore::new(0));
    let store = Arc::new(TestStore::gated(Arc::clone(&gate)));
    let harness = Harness::start_with_cap(Arc::clone(&store), 64, 1, HeldRowCap::new(CAP));
    let deadline = Instant::now() + Duration::from_secs(20);
    let now = unix_now_ms();
    let old = now - 30 * 60_000;
    let newest = now - 5 * 60_000;

    // The writer takes the first job and hangs in the store; the queue's
    // single slot then fills once and refuses everything after.
    harness.send(connection_at(1_000, 1, old), deadline).await;
    let mut sent = 1u64;
    assert!(
        wait_until(
            || store.entered.load(Ordering::SeqCst) > 0,
            Duration::from_secs(10)
        )
        .await,
        "a write reaches the store"
    );
    let mut port = 2u16;
    while harness.report.dropped_rows() == 0 {
        assert!(Instant::now() < deadline, "held rows never hit the cap");
        for _ in 0..CAP {
            harness
                .send(connection_at(1_000, port, old), deadline)
                .await;
            port += 1;
            sent += 1;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Several refused rollup ticks after the last send: every old bucket
    // is held (and capped) before the newest arrive.
    let deferrals = harness.report.deferrals();
    assert!(
        wait_until(
            || harness.report.deferrals() >= deferrals + 3,
            Duration::from_secs(10)
        )
        .await
    );
    let before = harness.report.dropped_rows();
    for offset in 0..NEWEST {
        harness
            .send(connection_at(1_000, NEWEST_PORT + offset, newest), deadline)
            .await;
        sent += 1;
    }
    assert!(
        wait_until(
            || harness.report.dropped_rows() >= before + u64::from(NEWEST),
            Duration::from_secs(10)
        )
        .await,
        "the newest buckets push the oldest out"
    );
    assert!(
        wait_until(
            || harness.note().contains("rows dropped in the last 10 min"),
            Duration::from_secs(10)
        )
        .await,
        "note: {:?}",
        harness.note()
    );
    assert!(harness.note().contains("persistence backlog: "));
    assert!(store.log().is_empty(), "nothing commits while hanging");

    gate.add_permits(1);
    let report = Arc::clone(&harness.report);
    harness.stop().await;

    let rows = store.rows.lock().unwrap().clone();
    let committed: u64 = rows.iter().map(|row| row.connection_count).sum();
    assert_eq!(
        committed + report.dropped_rows(),
        sent,
        "every connection either lands or is counted as dropped"
    );
    let newest_landed: u64 = rows
        .iter()
        .filter(|row| row.remote.port >= NEWEST_PORT)
        .map(|row| row.connection_count)
        .sum();
    assert_eq!(newest_landed, u64::from(NEWEST), "the newest rows are kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_store_surfaces_the_persistence_note() {
    let store = Arc::new(TestStore {
        fail: true,
        ..TestStore::default()
    });
    let harness = Harness::start(Arc::clone(&store), 64, 8);
    harness
        .send(connection(2_000), Instant::now() + Duration::from_secs(5))
        .await;
    let noted = wait_until(
        || {
            let note = harness.note();
            note.contains("persistence errors in the last 10 min: ")
                && note.contains("(last: persistence error: disk full)")
        },
        Duration::from_secs(10),
    )
    .await;
    assert!(noted, "note: {:?}", harness.note());
    match harness.inner.health() {
        CollectorHealth::Degraded { reason } => assert!(reason.contains("persistence errors")),
        other => panic!("expected degraded health, got {other:?}"),
    }
    harness.stop().await;
}

/// First `NewAppConnection` the pump announces for one connection by
/// `pid`, with or without a live subscriber, plus the stored view's state.
async fn announced_app(subscribed: bool, pid: u32) -> (ActivityEvent, bool, usize, usize) {
    let harness = Harness::start(Arc::new(TestStore::default()), 64, 8);
    let mut events = harness.inner.events.subscribe();
    let _subscription = subscribed.then(|| LiveSubscription::new(&harness.inner));
    harness
        .send(
            connection_at(pid, 443, unix_now_ms()),
            Instant::now() + Duration::from_secs(5),
        )
        .await;
    let announced = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(Event::Activity(event @ ActivityEvent::NewAppConnection { .. })) =
                events.recv().await
            {
                break event;
            }
        }
    })
    .await
    .expect("the app is announced");
    let settled = wait_until(
        || {
            let state = read(&harness.inner.state);
            !state.live.apps.is_empty() && state.live_full == subscribed
        },
        Duration::from_secs(10),
    )
    .await;
    assert!(settled, "a view with the app totals is stored");
    let (full, apps, rows) = {
        let state = read(&harness.inner.state);
        (
            state.live_full,
            state.live.apps.len(),
            state.live.flows.len(),
        )
    };
    harness.stop().await;
    (announced, full, apps, rows)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_subscriber_skips_flow_rows_but_the_detector_still_announces() {
    let (without, full, apps, rows) = announced_app(false, 3_000).await;
    assert!(!full);
    assert_eq!((apps, rows), (1, 0), "totals kept, flow rows skipped");

    let (with, full, apps, rows) = announced_app(true, 3_000).await;
    assert!(full);
    assert_eq!((apps, rows), (1, 1));

    let (
        ActivityEvent::NewAppConnection {
            app: a,
            remote: ra,
            transport: ta,
            ..
        },
        ActivityEvent::NewAppConnection {
            app: b,
            remote: rb,
            transport: tb,
            ..
        },
    ) = (without, with)
    else {
        unreachable!()
    };
    assert_eq!(a.app_identity_id, b.app_identity_id);
    assert_eq!((ra, ta), (rb, tb));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_one_shot_read_without_subscribers_still_gets_flow_rows() {
    let harness = Harness::start(Arc::new(TestStore::default()), 64, 8);
    let mut events = harness.inner.events.subscribe();
    harness
        .send(
            connection_at(3_100, 443, unix_now_ms()),
            Instant::now() + Duration::from_secs(5),
        )
        .await;
    // Wait for a flush that skipped the rows.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(
            events.recv().await,
            Ok(Event::Activity(ActivityEvent::NewAppConnection { .. }))
        ) {}
    })
    .await
    .expect("the app is announced");
    assert!(!read(&harness.inner.state).live_full);

    let monitor = WindowsNetworkMonitor {
        inner: Arc::clone(&harness.inner),
    };
    let view = monitor.live_view().await;
    assert_eq!(view.flows.len(), 1);
    harness.stop().await;
}
