//! Bounded single-writer queue that moves network store writes off the pump
//! drain path. Jobs commit in FIFO order so identities always land before
//! the rows that reference them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uplink_core::identity::AppIdentity;
use uplink_proto::network::FlowRollup;

use super::persist::FlowPersistence;

/// Store jobs queued ahead of the writer task. A job is a whole rollup batch
/// or one batch of identities, so a full queue already means the store has
/// stalled for many ticks; a pump then keeps the data held instead, where it
/// stays in commit order, merges into the next batch rather than piling up
/// copies, and still reaches the final flush.
pub const PERSIST_QUEUE_CAPACITY: usize = 64;
/// Bound on how long a stop waits for the final store writes.
pub const PERSIST_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause between pushes of a final flush while the queue is full.
const PERSIST_RETRY: Duration = Duration::from_millis(10);

/// One unit of store work.
#[derive(Debug, Clone, PartialEq)]
pub enum PersistJob {
    /// Upsert a single identity.
    Identity(AppIdentity),
    /// Upsert `identities`, then record `rows`.
    Batch {
        identities: Vec<AppIdentity>,
        rows: Vec<FlowRollup>,
    },
}

/// Shared write health, cheap to read from the pump.
#[derive(Debug, Default)]
pub struct PersistReport {
    persist_errors: AtomicU64,
    deferrals: AtomicU64,
    dropped_rows: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl PersistReport {
    /// Lifetime count of failed store calls.
    pub fn persist_errors(&self) -> u64 {
        self.persist_errors.load(Ordering::Relaxed)
    }

    /// Lifetime count of pushes handed back because the queue was full.
    pub fn deferrals(&self) -> u64 {
        self.deferrals.load(Ordering::Relaxed)
    }

    /// Lifetime count of held rollup rows dropped to keep a stalled store's
    /// backlog bounded.
    pub fn dropped_rows(&self) -> u64 {
        self.dropped_rows.load(Ordering::Relaxed)
    }

    pub fn record_dropped_rows(&self, rows: u64) {
        self.dropped_rows.fetch_add(rows, Ordering::Relaxed);
    }

    /// Text of the most recent store error.
    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn record_error(&self, text: String) {
        self.persist_errors.fetch_add(1, Ordering::Relaxed);
        *self
            .last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(text);
    }
}

/// Producer handle for the single writer task.
pub struct PersistQueue {
    tx: mpsc::Sender<PersistJob>,
    report: Arc<PersistReport>,
    writer: JoinHandle<()>,
}

impl PersistQueue {
    /// Starts the writer task on the current runtime. `capacity` is clamped to at least 1.
    pub fn spawn(store: Arc<dyn FlowPersistence>, capacity: usize) -> Self {
        let (tx, mut rx) = mpsc::channel(capacity.max(1));
        let report = Arc::new(PersistReport::default());
        let writer_report = Arc::clone(&report);
        let writer = tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                run_job(store.as_ref(), &writer_report, job).await;
            }
        });
        Self { tx, report, writer }
    }

    /// Shared write health.
    pub fn report(&self) -> Arc<PersistReport> {
        Arc::clone(&self.report)
    }

    /// Queues `job` without waiting. When the queue is full (or the writer is
    /// gone) the job is returned so the caller can keep it and retry later;
    /// each such return counts as a deferral.
    #[allow(clippy::result_large_err)] // the job is the error: it is handed back to the caller
    pub fn try_push(&self, job: PersistJob) -> Result<(), PersistJob> {
        match self.tx.try_reserve() {
            Ok(permit) => {
                permit.send(job);
                Ok(())
            }
            Err(_) => {
                self.report.deferrals.fetch_add(1, Ordering::Relaxed);
                Err(job)
            }
        }
    }

    /// Retries `job` until the queue takes it or `deadline` passes. Only a
    /// final flush waits like this; a pump's drain path uses [`Self::try_push`].
    pub async fn push_until(&self, mut job: PersistJob, deadline: tokio::time::Instant) -> bool {
        loop {
            match self.try_push(job) {
                Ok(()) => return true,
                Err(back) if tokio::time::Instant::now() < deadline => {
                    job = back;
                    tokio::time::sleep(PERSIST_RETRY).await;
                }
                Err(_) => {
                    tracing::warn!("network store backlog at stop: final writes dropped");
                    return false;
                }
            }
        }
    }

    /// Closes the queue and waits up to `timeout` for queued jobs to commit.
    /// Returns `false` when the timeout elapsed first (the writer is aborted).
    pub async fn close_and_drain(self, timeout: Duration) -> bool {
        let Self { tx, mut writer, .. } = self;
        drop(tx);
        match tokio::time::timeout(timeout, &mut writer).await {
            Ok(_) => true,
            Err(_) => {
                writer.abort();
                false
            }
        }
    }
}

async fn run_job(store: &dyn FlowPersistence, report: &PersistReport, job: PersistJob) {
    match job {
        PersistJob::Identity(identity) => {
            if let Err(err) = store.upsert_identity(identity).await {
                report.record_error(err.to_string());
            }
        }
        PersistJob::Batch { identities, rows } => {
            for identity in identities {
                if let Err(err) = store.upsert_identity(identity).await {
                    report.record_error(err.to_string());
                }
            }
            if !rows.is_empty() {
                if let Err(err) = store.record_rollups(rows).await {
                    report.record_error(err.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::sync::Semaphore;
    use uplink_proto::network::{
        AppRef, FlowTable, FlowTableQuery, MapActivity, MapActivityQuery, MapSnapshot,
        MapSnapshotQuery, TrafficHistory,
    };
    use uplink_proto::query::{EventQuery, HistoryQuery};

    use super::*;
    use crate::error::PersistError;

    #[derive(Default)]
    struct FakeStore {
        log: Mutex<Vec<String>>,
        fail_rows: bool,
        gate: Option<Arc<Semaphore>>,
    }

    #[async_trait]
    impl FlowPersistence for FakeStore {
        async fn upsert_identity(&self, identity: AppIdentity) -> Result<(), PersistError> {
            if let Some(gate) = &self.gate {
                gate.acquire().await.unwrap().forget();
            }
            self.log.lock().unwrap().push(format!("id:{}", identity.id));
            Ok(())
        }

        async fn record_rollups(&self, rows: Vec<FlowRollup>) -> Result<(), PersistError> {
            if self.fail_rows {
                return Err(PersistError("disk full".into()));
            }
            self.log
                .lock()
                .unwrap()
                .push(format!("rows:{}", rows.len()));
            Ok(())
        }

        async fn query_flows(
            &self,
            _: EventQuery,
            _: Option<String>,
        ) -> Result<Vec<FlowRollup>, PersistError> {
            Ok(Vec::new())
        }

        async fn traffic_history(
            &self,
            _: Option<String>,
            _: HistoryQuery,
        ) -> Result<TrafficHistory, PersistError> {
            Err(PersistError("unused".into()))
        }

        async fn list_apps(&self, _: EventQuery) -> Result<Vec<AppRef>, PersistError> {
            Ok(Vec::new())
        }

        async fn map_snapshot(&self, _: MapSnapshotQuery) -> Result<MapSnapshot, PersistError> {
            Err(PersistError("unused".into()))
        }

        async fn map_activity(&self, _: MapActivityQuery) -> Result<MapActivity, PersistError> {
            Err(PersistError("unused".into()))
        }

        async fn flow_table(&self, _: FlowTableQuery) -> Result<FlowTable, PersistError> {
            Err(PersistError("unused".into()))
        }

        async fn known_app_ids(&self) -> Result<Vec<String>, PersistError> {
            Ok(Vec::new())
        }
    }

    fn identity(id: &str) -> AppIdentity {
        AppIdentity {
            id: id.into(),
            exe_path: format!("/bin/{id}"),
            file_hash: None,
            signer: None,
            windows_service: None,
            systemd_unit: None,
            cgroup_path: None,
            first_seen: time::OffsetDateTime::UNIX_EPOCH,
            last_seen: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn row() -> FlowRollup {
        FlowRollup {
            bucket_start_unix_ms: Default::default(),
            app_identity_id: "a".into(),
            transport: uplink_proto::network::Transport::Tcp,
            remote: uplink_proto::network::RemoteEndpoint::new(
                "10.0.0.1".parse().unwrap(),
                443,
                None,
                uplink_proto::network::HostSource::None,
            ),
            bytes_sent: None,
            bytes_recv: None,
            connection_count: 1,
        }
    }

    fn log(store: &FakeStore) -> Vec<String> {
        store.log.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn commits_fifo_with_identities_before_rows() {
        let store = Arc::new(FakeStore::default());
        let queue = PersistQueue::spawn(store.clone(), 8);
        queue.try_push(PersistJob::Identity(identity("a"))).unwrap();
        queue
            .try_push(PersistJob::Batch {
                identities: vec![identity("b"), identity("c")],
                rows: vec![row()],
            })
            .unwrap();
        queue.try_push(PersistJob::Identity(identity("d"))).unwrap();
        assert!(queue.close_and_drain(Duration::from_secs(5)).await);
        assert_eq!(log(&store), ["id:a", "id:b", "id:c", "rows:1", "id:d"]);
    }

    #[tokio::test]
    async fn store_errors_land_in_the_report() {
        let store = Arc::new(FakeStore {
            fail_rows: true,
            ..FakeStore::default()
        });
        let queue = PersistQueue::spawn(store, 4);
        let report = queue.report();
        queue
            .try_push(PersistJob::Batch {
                identities: vec![identity("a")],
                rows: vec![row()],
            })
            .unwrap();
        assert!(queue.close_and_drain(Duration::from_secs(5)).await);
        assert_eq!(report.persist_errors(), 1);
        assert!(report.last_error().unwrap().contains("disk full"));
        assert_eq!(report.deferrals(), 0);
    }

    #[tokio::test]
    async fn full_queue_returns_the_job_and_counts_a_deferral() {
        let gate = Arc::new(Semaphore::new(0));
        let store = Arc::new(FakeStore {
            gate: Some(Arc::clone(&gate)),
            ..FakeStore::default()
        });
        let queue = PersistQueue::spawn(store.clone(), 1);
        // The writer takes the first job and blocks on the gate; the second
        // fills the single slot.
        queue.try_push(PersistJob::Identity(identity("a"))).unwrap();
        tokio::task::yield_now().await;
        queue.try_push(PersistJob::Identity(identity("b"))).unwrap();
        let back = queue
            .try_push(PersistJob::Identity(identity("c")))
            .unwrap_err();
        assert_eq!(back, PersistJob::Identity(identity("c")));
        assert_eq!(queue.report().deferrals(), 1);

        gate.add_permits(3);
        let mut pending = Some(back);
        while let Some(job) = pending.take() {
            if let Err(job) = queue.try_push(job) {
                pending = Some(job);
                tokio::task::yield_now().await;
            }
        }
        assert!(queue.close_and_drain(Duration::from_secs(5)).await);
        assert_eq!(log(&store), ["id:a", "id:b", "id:c"]);
    }

    #[tokio::test]
    async fn push_until_waits_for_room_then_gives_up_at_the_deadline() {
        let gate = Arc::new(Semaphore::new(0));
        let store = Arc::new(FakeStore {
            gate: Some(Arc::clone(&gate)),
            ..FakeStore::default()
        });
        let queue = PersistQueue::spawn(store.clone(), 1);
        queue.try_push(PersistJob::Identity(identity("a"))).unwrap();
        tokio::task::yield_now().await;
        queue.try_push(PersistJob::Identity(identity("b"))).unwrap();

        let soon = tokio::time::Instant::now() + Duration::from_millis(30);
        assert!(
            !queue
                .push_until(PersistJob::Identity(identity("x")), soon)
                .await
        );

        let releaser = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move {
                tokio::time::sleep(Duration::from_millis(30)).await;
                gate.add_permits(3);
            }
        });
        let later = tokio::time::Instant::now() + Duration::from_secs(5);
        assert!(
            queue
                .push_until(PersistJob::Identity(identity("c")), later)
                .await
        );
        releaser.await.unwrap();
        assert!(queue.close_and_drain(Duration::from_secs(5)).await);
        assert_eq!(log(&store), ["id:a", "id:b", "id:c"]);
    }

    #[tokio::test]
    async fn close_times_out_on_a_stuck_writer() {
        let store = Arc::new(FakeStore {
            gate: Some(Arc::new(Semaphore::new(0))),
            ..FakeStore::default()
        });
        let queue = PersistQueue::spawn(store, 2);
        queue.try_push(PersistJob::Identity(identity("a"))).unwrap();
        assert!(!queue.close_and_drain(Duration::from_millis(50)).await);
    }
}
