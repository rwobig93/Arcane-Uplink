//! Single-writer architecture: exactly one `Connection` in the whole
//! process ever opens the database for writing, owned by the internal
//! [`WriterLoop`] running on its own named thread. Every other component
//! (repositories, rollup job, retention job) submits write closures through
//! [`StoreWriter::submit`] instead of touching a connection directly -
//! `open_writer_connection` in `schema.rs` is the *only* crate-private
//! constructor of a write connection, so this invariant can't be bypassed
//! from within the crate, and the type is never exposed to callers outside
//! it.
//!
//! The loop runs on a dedicated OS thread rather than a tokio task because
//! every commit, checkpoint and long maintenance write is synchronous
//! SQLite work that would otherwise stall a runtime worker. The thread
//! drains whatever is still queued and exits once the last [`StoreWriter`]
//! handle is dropped.
//!
//! Writes are batched into a single transaction, flushed whenever the batch
//! reaches [`BatchConfig::max_rows`] rows or [`BatchConfig::flush_interval`]
//! elapses since the oldest unflushed write in the batch - whichever comes
//! first. A write counts as one row unless it declares more (see
//! `StoreWriter::submit_rows`), so one multi-row write such as
//! `MetricsRepo::insert_samples` fills the batch by the rows it carries
//! rather than hiding them behind a single queue entry. Each write runs
//! inside its own savepoint, so a failing write is rolled back and fails
//! alone while the rest of its batch still commits.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, Transaction};
use tokio::sync::{oneshot, Semaphore};

use crate::error::StoreError;

/// Writes that may wait in the queue before callers are held back. Bounded
/// so a stalled writer applies backpressure to callers rather than growing
/// memory unboundedly.
const QUEUE_CAPACITY: usize = 4096;

/// Rows a write declares, well above any batch size, so its batch commits as
/// soon as it is queued instead of waiting out the flush interval.
pub(crate) const FLUSH_NOW_ROWS: usize = 1 << 20;

const WRITER_THREAD_NAME: &str = "uplink-store-writer";

const SAVEPOINT_JOB: &str = "SAVEPOINT uplink_write_job";
const RELEASE_JOB: &str = "RELEASE uplink_write_job";
const ROLLBACK_JOB: &str = "ROLLBACK TO uplink_write_job; RELEASE uplink_write_job";

/// Batching policy for a [`StoreWriter`]. [`Default`] is
/// 500 rows / 1s; [`crate::config::StoreConfig`] exposes
/// both knobs for callers that need a different throughput/latency
/// trade-off (e.g. tests wanting fast flushes for sparse, one-off writes).
#[derive(Debug, Clone, Copy)]
pub struct BatchConfig {
    /// Flush a batch once the writes queued in it declare this many rows in
    /// total (a plain write declares one), even if the interval hasn't
    /// elapsed yet.
    pub max_rows: usize,
    /// Flush any non-empty batch at least this often, even if it hasn't
    /// reached `max_rows` yet.
    pub flush_interval: Duration,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            max_rows: 500,
            flush_interval: Duration::from_secs(1),
        }
    }
}

/// A single write operation: a closure given a `rusqlite::Transaction` so it
/// can execute one or more statements atomically. Boxed so
/// [`StoreWriter::submit`] can accept any repository's closure without the
/// writer loop needing to know about domain types.
type WriteOp = Box<dyn FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static>;

type Ack = oneshot::Sender<Result<(), StoreError>>;

enum Op {
    Write(WriteOp),
    /// `PRAGMA wal_checkpoint(TRUNCATE)`, run between transactions: SQLite
    /// rejects a checkpoint on a connection with an open write transaction.
    Checkpoint,
    /// Work that must run outside any transaction, such as `VACUUM`; also
    /// run between transactions.
    Exclusive(ExclusiveOp),
}

/// Takes the connection outside any transaction and hands its own result
/// back through a channel it captured.
type ExclusiveOp = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

struct WriteJob {
    op: Op,
    /// Rows this job contributes towards [`BatchConfig::max_rows`].
    rows: usize,
    ack: Ack,
}

/// Handle callers use to enqueue writes. Cheap to clone (a channel sender
/// and an `Arc`) - every repository and background job holds one.
#[derive(Clone)]
pub struct StoreWriter {
    sender: mpsc::Sender<WriteJob>,
    /// Free queue slots. A caller takes one before sending and the writer
    /// thread hands it back as it takes the job off the queue, which bounds
    /// the queue like a bounded channel while the thread can still wait on
    /// it with a timeout.
    capacity: Arc<Semaphore>,
}

impl StoreWriter {
    /// Starts the writer thread, taking ownership of the already-opened,
    /// already-migrated write connection.
    pub(crate) fn spawn(conn: Connection, batch_config: BatchConfig) -> Result<Self, StoreError> {
        let (sender, receiver) = mpsc::channel();
        let capacity = Arc::new(Semaphore::new(QUEUE_CAPACITY));
        let writer_loop = WriterLoop {
            conn,
            receiver,
            batch_config,
            capacity: Arc::clone(&capacity),
        };
        std::thread::Builder::new()
            .name(WRITER_THREAD_NAME.into())
            .spawn(move || writer_loop.run())?;
        Ok(Self { sender, capacity })
    }

    /// Enqueues a write, returning as soon as it is in the queue (this
    /// only awaits backpressure, i.e. the queue having free capacity -
    /// not the write's batch actually committing) together with a receiver
    /// ("ack") that resolves once its batch commits (or the write fails).
    /// Enqueue order for a single `StoreWriter` handle called from a single
    /// task is preserved (the sends happen in program order), which is what
    /// makes this usable as a low-level primitive for high-throughput
    /// callers that want to pipeline many writes without paying a full
    /// commit round trip per write - enqueue everything, then await only the
    /// *last* ack as a completion barrier for everything enqueued before it.
    pub async fn enqueue<F>(
        &self,
        op: F,
    ) -> Result<oneshot::Receiver<Result<(), StoreError>>, StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
    {
        self.send(Op::Write(Box::new(op)), 1).await
    }

    async fn send(
        &self,
        op: Op,
        rows: usize,
    ) -> Result<oneshot::Receiver<Result<(), StoreError>>, StoreError> {
        let slot = self
            .capacity
            .acquire()
            .await
            .map_err(|_| StoreError::WriterClosed)?;
        let (ack_tx, ack_rx) = oneshot::channel();
        self.sender
            .send(WriteJob {
                op,
                rows,
                ack: ack_tx,
            })
            .map_err(|_| StoreError::WriterClosed)?;
        // The writer thread returns the slot when it receives the job.
        slot.forget();
        Ok(ack_rx)
    }

    /// Writes committed WAL frames back into the main file and truncates the
    /// WAL. Writes queued before it commit first.
    pub async fn checkpoint(&self) -> Result<(), StoreError> {
        self.send(Op::Checkpoint, 1)
            .await?
            .await
            .map_err(|_| StoreError::WriterClosed)?
    }

    /// `PRAGMA wal_checkpoint(PASSIVE)`: copies committed WAL frames into the
    /// main file as far as open readers allow, without waiting on them or
    /// truncating the WAL. Under `synchronous = NORMAL` this sync is what
    /// makes earlier commits survive a power loss, so running it on a timer
    /// bounds that loss window. Writes queued before it commit first.
    pub async fn passive_checkpoint(&self) -> Result<(), StoreError> {
        self.run_exclusive(|conn| {
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_row| Ok(()))
                .map_err(StoreError::from)
        })
        .await
    }

    /// Runs `op` on the write connection with no transaction open, between
    /// batches: writes queued before it commit first, and writes queued while
    /// it runs wait in the queue (holding callers back once it is full) and
    /// commit after it.
    pub(crate) async fn run_exclusive<T, F>(&self, op: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (result_tx, result_rx) = oneshot::channel();
        let op: ExclusiveOp = Box::new(move |conn| {
            let _ = result_tx.send(op(conn));
        });
        self.send(Op::Exclusive(op), 1)
            .await?
            .await
            .map_err(|_| StoreError::WriterClosed)??;
        result_rx.await.map_err(|_| StoreError::WriterClosed)?
    }

    /// Enqueues a write and awaits its batch's commit (or the error that
    /// failed it). Returning a future lets callers await durability when
    /// they need it (most repository methods do exactly this). Shares
    /// [`Self::enqueue`]'s queue and ordering; callers that want to pipeline
    /// many writes without waiting on each one's commit should use `enqueue`
    /// directly instead.
    ///
    /// A write whose closure fails is rolled back on its own and returns
    /// [`StoreError::WriteFailed`]; the other writes in its batch are not
    /// affected. Only a failure that ends the whole transaction (the commit
    /// itself, or an error after which SQLite rolls the transaction back)
    /// fails every write in the batch.
    pub async fn submit<F>(&self, op: F) -> Result<(), StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
    {
        self.submit_rows(1, op).await
    }

    /// [`Self::submit`] for a write that produces a value, handed back once
    /// its batch has committed. Shares `submit`'s batching and error
    /// semantics; a value is never returned for a write that failed or whose
    /// batch failed to commit.
    pub async fn submit_returning<T, F>(&self, op: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
    {
        self.submit_rows_returning(1, op).await
    }

    /// [`Self::submit_returning`] declaring `rows` rows, as [`Self::submit_rows`].
    pub(crate) async fn submit_rows_returning<T, F>(
        &self,
        rows: usize,
        op: F,
    ) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
    {
        let (value_tx, value_rx) = oneshot::channel();
        self.submit_rows(rows, move |tx| {
            let value = op(tx)?;
            let _ = value_tx.send(value);
            Ok(())
        })
        .await?;
        value_rx.await.map_err(|_| StoreError::WriterClosed)
    }

    /// [`Self::submit`] for one write that inserts `rows` rows, so the batch
    /// it joins reaches [`BatchConfig::max_rows`] by the rows actually
    /// written. A write declaring at least `max_rows` rows flushes as soon as
    /// it is queued instead of waiting out the flush interval.
    pub(crate) async fn submit_rows<F>(&self, rows: usize, op: F) -> Result<(), StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
    {
        self.send(Op::Write(Box::new(op)), rows.max(1))
            .await?
            .await
            .map_err(|_| StoreError::WriterClosed)?
    }
}

/// Outcome of one write inside the batch transaction.
enum Applied {
    /// The write's changes are part of the transaction.
    Kept,
    /// The write failed and its changes were rolled back; the rest of the
    /// batch is unaffected.
    Discarded(String),
    /// The write failed and the transaction can no longer be committed, so
    /// later writes in the batch are not run.
    BatchLost(String),
}

struct WriterLoop {
    conn: Connection,
    receiver: mpsc::Receiver<WriteJob>,
    batch_config: BatchConfig,
    capacity: Arc<Semaphore>,
}

impl Drop for WriterLoop {
    /// Wakes callers still waiting for a queue slot once the loop is gone
    /// (they get [`StoreError::WriterClosed`] instead of waiting forever).
    fn drop(&mut self) {
        self.capacity.close();
    }
}

impl WriterLoop {
    fn run(mut self) {
        let mut batch: Vec<WriteJob> = Vec::with_capacity(self.batch_config.max_rows);
        let mut batch_rows = 0usize;
        // Set the moment the first job lands in an otherwise-empty batch,
        // and cleared on every flush - so the interval is measured from
        // "how long has the oldest queued write been waiting", not reset by
        // every subsequent arrival (a steady trickle of writes must still
        // get flushed at least once per `flush_interval`).
        let mut deadline: Option<Instant> = None;

        loop {
            // A queued job is taken before an expired deadline is honoured:
            // `recv_timeout` tries the queue first even with no time left.
            let job = match deadline {
                Some(when) => {
                    match self
                        .receiver
                        .recv_timeout(when.saturating_duration_since(Instant::now()))
                    {
                        Ok(job) => Some(job),
                        Err(RecvTimeoutError::Timeout) => {
                            Self::flush(&mut self.conn, &mut batch);
                            batch_rows = 0;
                            deadline = None;
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => None,
                    }
                }
                None => self.receiver.recv().ok(),
            };

            match job {
                Some(job) => {
                    self.capacity.add_permits(1);
                    if batch.is_empty() {
                        deadline = Some(Instant::now() + self.batch_config.flush_interval);
                    }
                    batch_rows += job.rows;
                    batch.push(job);
                    if batch_rows >= self.batch_config.max_rows {
                        Self::flush(&mut self.conn, &mut batch);
                        batch_rows = 0;
                        deadline = None;
                    }
                }
                None => {
                    // Every sender dropped (Store dropped): flush whatever
                    // remains, then exit.
                    Self::flush(&mut self.conn, &mut batch);
                    return;
                }
            }
        }
    }

    /// Runs queued writes in one transaction per run between checkpoints and
    /// exclusive jobs and acks each write with its own outcome; checkpoints
    /// and exclusive jobs run between those transactions. An associated function (taking `&mut Connection`
    /// directly) so batching/flush semantics are testable without the
    /// writer thread.
    fn flush(conn: &mut Connection, batch: &mut Vec<WriteJob>) {
        let mut jobs = std::mem::take(batch).into_iter().peekable();
        while jobs.peek().is_some() {
            let mut writes = Vec::new();
            while let Some(job) = jobs.next_if(|job| matches!(job.op, Op::Write(_))) {
                if let Op::Write(op) = job.op {
                    writes.push((op, job.ack));
                }
            }
            Self::commit(conn, writes);
            if let Some(job) = jobs.next() {
                let result = match job.op {
                    Op::Checkpoint => conn
                        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_row| Ok(()))
                        .map_err(StoreError::from),
                    Op::Exclusive(op) => {
                        op(conn);
                        Ok(())
                    }
                    Op::Write(op) => {
                        Self::commit(conn, vec![(op, job.ack)]);
                        continue;
                    }
                };
                let _ = job.ack.send(result);
            }
        }
    }

    fn commit(conn: &mut Connection, writes: Vec<(WriteOp, Ack)>) {
        if writes.is_empty() {
            return;
        }
        let tx = match conn.transaction() {
            Ok(tx) => tx,
            Err(err) => {
                let message = err.to_string();
                for (_, ack) in writes {
                    Self::fail(ack, &message);
                }
                return;
            }
        };

        let mut applied = Vec::with_capacity(writes.len());
        let mut writes = writes.into_iter();
        let mut aborted: Option<String> = None;
        for (op, ack) in writes.by_ref() {
            match Self::apply_isolated(&tx, op) {
                Applied::Kept => applied.push(ack),
                Applied::Discarded(message) => Self::fail(ack, &message),
                Applied::BatchLost(message) => {
                    Self::fail(ack, &message);
                    aborted = Some(message);
                    break;
                }
            }
        }

        let result = match aborted {
            Some(message) => Err(message),
            None => tx.commit().map_err(|e| e.to_string()),
        };
        match result {
            Ok(()) => {
                for ack in applied {
                    // Best-effort ack: a dropped receiver (caller no longer
                    // interested) is not itself a store failure.
                    let _ = ack.send(Ok(()));
                }
            }
            Err(message) => {
                for ack in applied.into_iter().chain(writes.map(|(_, ack)| ack)) {
                    Self::fail(ack, &message);
                }
            }
        }
    }

    /// Runs one write inside its own savepoint, rolling back to it when the
    /// write fails so only that write's changes are discarded.
    fn apply_isolated(tx: &Transaction<'_>, op: WriteOp) -> Applied {
        let outcome = tx
            .prepare_cached(SAVEPOINT_JOB)
            .and_then(|mut savepoint| savepoint.execute([]))
            .and_then(|_| op(tx))
            .and_then(|()| tx.prepare_cached(RELEASE_JOB)?.execute([]).map(drop));
        let Err(err) = outcome else {
            return Applied::Kept;
        };
        let message = err.to_string();
        // Some errors (a full disk, I/O failure) make SQLite roll back the
        // whole transaction, taking the earlier writes with it. Neither that
        // nor a savepoint that cannot be rolled back may be committed.
        if tx.is_autocommit() || tx.execute_batch(ROLLBACK_JOB).is_err() {
            Applied::BatchLost(message)
        } else {
            Applied::Discarded(message)
        }
    }

    fn fail(ack: Ack, message: &str) {
        let _ = ack.send(Err(StoreError::WriteFailed(message.to_owned())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    /// Generous bound for anything that should complete promptly; a writer
    /// that instead waits out a long flush interval exceeds it.
    const PROMPT: Duration = Duration::from_secs(10);

    /// Long enough that no test sees an interval flush unless it waits for
    /// one on purpose.
    const NEVER: Duration = Duration::from_secs(3600);

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        create_table(&conn);
        conn
    }

    fn create_table(conn: &Connection) {
        conn.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER NOT NULL)",
            [],
        )
        .expect("create table");
    }

    fn count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .expect("count rows")
    }

    fn job(
        op: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
    ) -> (WriteJob, oneshot::Receiver<Result<(), StoreError>>) {
        let (ack, rx) = oneshot::channel();
        let job = WriteJob {
            op: Op::Write(Box::new(op)),
            rows: 1,
            ack,
        };
        (job, rx)
    }

    fn insert_job(v: i64, ack: Ack) -> WriteJob {
        WriteJob {
            op: Op::Write(Box::new(insert(v))),
            rows: 1,
            ack,
        }
    }

    fn insert(v: i64) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static {
        move |tx| {
            tx.execute("INSERT INTO t (v) VALUES (?1)", params![v])?;
            Ok(())
        }
    }

    /// Inserts a row, then fails, so a missing rollback would leave the
    /// row behind.
    fn insert_then_fail(
        v: i64,
    ) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static {
        move |tx| {
            tx.execute("INSERT INTO t (v) VALUES (?1)", params![v])?;
            tx.execute("INSERT INTO missing (v) VALUES (1)", [])?;
            Ok(())
        }
    }

    fn file_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join("writer.db");
        create_table(&Connection::open(&path).expect("open db file"));
        (dir, path)
    }

    #[test]
    fn flush_runs_every_job_in_one_transaction() {
        let mut conn = test_conn();
        let mut batch = Vec::new();
        for i in 0..3 {
            let (ack, _rx) = oneshot::channel();
            batch.push(insert_job(i, ack));
        }
        WriterLoop::flush(&mut conn, &mut batch);
        assert!(batch.is_empty(), "flush should drain the batch");
        assert_eq!(count(&conn), 3);
    }

    #[test]
    fn flush_acks_every_job_with_the_shared_result() {
        let mut conn = test_conn();
        let mut batch = Vec::new();
        let mut acks = Vec::new();
        for i in 0..2 {
            let (ack_tx, ack_rx) = oneshot::channel();
            acks.push(ack_rx);
            batch.push(insert_job(i, ack_tx));
        }
        WriterLoop::flush(&mut conn, &mut batch);
        for mut ack in acks {
            let outcome = ack.try_recv().expect("ack should be sent synchronously");
            assert!(outcome.is_ok());
        }
    }

    #[test]
    fn a_failing_write_fails_alone_and_the_rest_of_its_batch_commits() {
        let mut conn = test_conn();
        let (first, mut first_ack) = job(insert(1));
        let (bad, mut bad_ack) = job(insert_then_fail(2));
        let (last, mut last_ack) = job(insert(3));
        let mut batch = vec![first, bad, last];

        WriterLoop::flush(&mut conn, &mut batch);

        first_ack
            .try_recv()
            .expect("acked")
            .expect("first write commits");
        assert!(matches!(
            bad_ack.try_recv().expect("acked"),
            Err(StoreError::WriteFailed(message)) if message.contains("missing")
        ));
        last_ack
            .try_recv()
            .expect("acked")
            .expect("last write commits");
        let kept: Vec<i64> = conn
            .prepare("SELECT v FROM t ORDER BY v")
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows");
        assert_eq!(kept, [1, 3], "the failed write's own insert is rolled back");
        assert!(conn.is_autocommit(), "the batch transaction is closed");
    }

    /// A write that keeps its own savepoint (as `InstallsRepo::apply_pairings`
    /// does) still nests inside the per-write savepoint.
    #[test]
    fn a_write_with_its_own_savepoint_still_commits() {
        let mut conn = test_conn();
        let (nested, mut nested_ack) = job(|tx| {
            tx.execute_batch("SAVEPOINT inner")?;
            tx.execute("INSERT INTO t (v) VALUES (1)", [])?;
            tx.execute_batch("ROLLBACK TO inner; RELEASE inner")?;
            tx.execute("INSERT INTO t (v) VALUES (2)", [])?;
            Ok(())
        });
        let mut batch = vec![nested];
        WriterLoop::flush(&mut conn, &mut batch);
        nested_ack
            .try_recv()
            .expect("acked")
            .expect("write commits");
        let kept: i64 = conn
            .query_row("SELECT v FROM t", [], |row| row.get(0))
            .expect("one row");
        assert_eq!(kept, 2);
    }

    /// When a failure ends the transaction itself, the writes before it are
    /// gone too and the writes after it must not run outside a transaction.
    #[test]
    fn a_failure_that_ends_the_transaction_fails_the_whole_batch() {
        let mut conn = test_conn();
        let (first, mut first_ack) = job(insert(1));
        let (breaker, mut breaker_ack) = job(|tx| {
            tx.execute_batch("ROLLBACK")?;
            Err(rusqlite::Error::InvalidQuery)
        });
        let (last, mut last_ack) = job(insert(3));
        let mut batch = vec![first, breaker, last];

        WriterLoop::flush(&mut conn, &mut batch);

        for ack in [&mut first_ack, &mut breaker_ack, &mut last_ack] {
            assert!(matches!(
                ack.try_recv().expect("acked"),
                Err(StoreError::WriteFailed(_))
            ));
        }
        assert_eq!(count(&conn), 0, "no write survives or runs in autocommit");
    }

    /// A failed write whose savepoint can no longer be rolled back would
    /// otherwise commit its changes while being reported as failed.
    #[test]
    fn a_failed_write_that_cannot_be_rolled_back_fails_the_whole_batch() {
        let mut conn = test_conn();
        let (first, mut first_ack) = job(insert(1));
        let (escaper, mut escaper_ack) = job(|tx| {
            tx.execute_batch(RELEASE_JOB)?;
            tx.execute("INSERT INTO t (v) VALUES (2)", [])?;
            Err(rusqlite::Error::InvalidQuery)
        });
        let (last, mut last_ack) = job(insert(3));
        let mut batch = vec![first, escaper, last];

        WriterLoop::flush(&mut conn, &mut batch);

        for ack in [&mut first_ack, &mut escaper_ack, &mut last_ack] {
            assert!(matches!(
                ack.try_recv().expect("acked"),
                Err(StoreError::WriteFailed(_))
            ));
        }
        assert_eq!(count(&conn), 0, "nothing from the lost batch commits");
        assert!(conn.is_autocommit(), "the batch transaction is closed");
    }

    /// A checkpoint queued behind other writes in the same batch must not
    /// run inside their transaction (SQLite answers `database table is
    /// locked`) and so fail every write batched with it.
    #[test]
    fn checkpoints_batched_between_writes_run_outside_the_transaction() {
        let mut conn = test_conn();
        let mut acks = Vec::new();
        let mut batch = Vec::new();
        for op in [None, Some(Op::Checkpoint), None] {
            let (ack_tx, ack_rx) = oneshot::channel();
            acks.push(ack_rx);
            batch.push(match op {
                Some(op) => WriteJob {
                    op,
                    rows: 1,
                    ack: ack_tx,
                },
                None => insert_job(acks.len() as i64, ack_tx),
            });
        }
        WriterLoop::flush(&mut conn, &mut batch);
        for mut ack in acks {
            ack.try_recv().expect("acked").expect("job succeeds");
        }
        assert_eq!(count(&conn), 2);
    }

    /// An exclusive job batched between writes sees the writes before it
    /// committed, runs with no transaction open, and the writes after it
    /// still commit.
    #[tokio::test]
    async fn an_exclusive_job_runs_between_the_writes_around_it_outside_a_transaction() {
        let config = BatchConfig {
            max_rows: 10_000,
            flush_interval: Duration::from_millis(50),
        };
        let writer = StoreWriter::spawn(test_conn(), config).expect("spawn");
        let before = writer.enqueue(insert(1)).await.expect("enqueue");
        let exclusive = writer.run_exclusive(|conn| {
            let rows = count(conn);
            Ok((rows, conn.is_autocommit()))
        });
        let after = async {
            tokio::task::yield_now().await;
            writer.submit(insert(2)).await
        };
        let (seen, after) = tokio::time::timeout(PROMPT, async { tokio::join!(exclusive, after) })
            .await
            .expect("the batch flushes");
        before.await.expect("acked").expect("earlier write commits");
        after.expect("later write commits");
        assert_eq!(seen.expect("exclusive job runs"), (1, true));
        assert_eq!(writer.submit_returning(count_in).await.expect("count"), 2);
    }

    #[tokio::test]
    async fn an_exclusive_job_error_reaches_its_caller_and_the_writer_carries_on() {
        let writer = StoreWriter::spawn(test_conn(), BatchConfig::default()).expect("spawn");
        let failed: Result<(), StoreError> = writer
            .run_exclusive(|conn| {
                conn.execute_batch("VACUUM missing")
                    .map_err(StoreError::from)
            })
            .await;
        assert!(matches!(failed, Err(StoreError::Sqlite(_))), "{failed:?}");
        writer.submit(insert(1)).await.expect("writes go on");
    }

    /// The committed row reaches the main database file, so a copy of that
    /// file without its WAL already holds it.
    #[tokio::test]
    async fn a_passive_checkpoint_moves_committed_writes_into_the_main_file() {
        let (dir, path) = file_db();
        let conn = Connection::open(&path).expect("open");
        conn.pragma_update(None, "journal_mode", "WAL")
            .expect("wal mode");
        conn.pragma_update(None, "wal_autocheckpoint", 0)
            .expect("no automatic checkpoints");
        let writer = StoreWriter::spawn(conn, BatchConfig::default()).expect("spawn");
        let main_file_rows = |name: &str| {
            let copy = dir.path().join(name);
            std::fs::copy(&path, &copy).expect("copy the main file");
            count(&Connection::open(&copy).expect("open the copy"))
        };

        writer.submit(insert(1)).await.expect("write commits");
        assert_eq!(main_file_rows("before.db"), 0, "the row is only in the WAL");

        tokio::time::timeout(PROMPT, writer.passive_checkpoint())
            .await
            .expect("the checkpoint runs")
            .expect("the checkpoint succeeds");
        assert_eq!(main_file_rows("after.db"), 1);
    }

    #[tokio::test]
    async fn the_loop_runs_on_its_own_named_thread() {
        let writer = StoreWriter::spawn(test_conn(), BatchConfig::default()).expect("spawn");
        let caller = std::thread::current().id();
        let (thread_id, thread_name) = writer
            .submit_returning(|_tx| {
                let thread = std::thread::current();
                Ok((thread.id(), thread.name().map(str::to_owned)))
            })
            .await
            .expect("write runs");
        assert_ne!(thread_id, caller);
        assert_eq!(thread_name.as_deref(), Some(WRITER_THREAD_NAME));
    }

    #[tokio::test]
    async fn batch_flushes_on_size_threshold_without_waiting_for_interval() {
        let config = BatchConfig {
            flush_interval: NEVER,
            ..BatchConfig::default()
        };
        let writer = StoreWriter::spawn(test_conn(), config).expect("spawn");

        // None of these needs the interval to fire once the
        // threshold-triggering write lands, since they all land in the same
        // batch.
        let mut handles = Vec::new();
        for i in 0..config.max_rows {
            let writer = writer.clone();
            handles.push(tokio::spawn(async move {
                writer.submit(insert(i as i64)).await
            }));
        }
        tokio::time::timeout(PROMPT, async {
            for handle in handles {
                handle.await.expect("task join").expect("write ack");
            }
        })
        .await
        .expect("a full batch flushes without waiting for the interval");
    }

    /// One write carrying a full batch's worth of rows must commit as soon as
    /// it is queued. Counting it as a single queue entry instead left a
    /// multi-row `insert_samples` waiting out the flush interval (and let
    /// hundreds of such writes pile into one oversized transaction).
    #[tokio::test]
    async fn a_write_declaring_max_rows_flushes_without_waiting_for_interval() {
        let config = BatchConfig {
            flush_interval: NEVER,
            ..BatchConfig::default()
        };
        let writer = StoreWriter::spawn(test_conn(), config).expect("spawn");

        let rows = config.max_rows;
        let write = writer.submit_rows(rows, move |tx| {
            let mut stmt = tx.prepare_cached("INSERT INTO t (v) VALUES (?1)")?;
            for i in 0..rows {
                stmt.execute(params![i as i64])?;
            }
            Ok(())
        });
        tokio::time::timeout(PROMPT, write)
            .await
            .expect("a write declaring max_rows waited for the flush interval")
            .expect("write ack");
    }

    #[tokio::test]
    async fn batch_flushes_on_interval_when_below_size_threshold() {
        let config = BatchConfig {
            flush_interval: Duration::from_millis(50),
            ..BatchConfig::default()
        };
        let writer = StoreWriter::spawn(test_conn(), config).expect("spawn");

        let queued_at = Instant::now();
        tokio::time::timeout(PROMPT, writer.submit(insert(42)))
            .await
            .expect("a lone write flushes once the interval elapses")
            .expect("write ack");
        assert!(
            queued_at.elapsed() >= config.flush_interval,
            "a lone write flushed after {:?}, before the interval",
            queued_at.elapsed()
        );
    }

    /// End to end through the writer thread: the batch shares one
    /// transaction, yet only the failing write is reported as failed.
    #[tokio::test]
    async fn a_failing_submit_does_not_fail_the_writes_batched_with_it() {
        let (_dir, path) = file_db();
        let config = BatchConfig {
            max_rows: 3,
            flush_interval: NEVER,
        };
        let writer =
            StoreWriter::spawn(Connection::open(&path).expect("open"), config).expect("spawn");

        let (good, bad, other) = tokio::time::timeout(PROMPT, async {
            tokio::join!(
                writer.submit(insert(1)),
                writer.submit(insert_then_fail(2)),
                writer.submit(insert(3)),
            )
        })
        .await
        .expect("the third write fills and flushes the batch");

        good.expect("good write commits");
        assert!(matches!(bad, Err(StoreError::WriteFailed(_))));
        other.expect("other good write commits");
        assert_eq!(count(&Connection::open(&path).expect("reopen")), 2);
    }

    #[tokio::test]
    async fn queued_writes_drain_and_the_thread_exits_when_every_handle_drops() {
        let (_dir, path) = file_db();
        let config = BatchConfig {
            max_rows: 10_000,
            flush_interval: NEVER,
        };
        let writer =
            StoreWriter::spawn(Connection::open(&path).expect("open"), config).expect("spawn");
        let capacity = Arc::clone(&writer.capacity);
        let other_handle = writer.clone();

        let mut acks = Vec::new();
        for v in 0..5 {
            acks.push(writer.enqueue(insert(v)).await.expect("enqueue"));
        }
        drop(writer);
        assert!(
            !capacity.is_closed(),
            "a remaining handle keeps the writer running"
        );
        drop(other_handle);

        tokio::time::timeout(PROMPT, async {
            for ack in acks {
                ack.await.expect("acked").expect("queued write commits");
            }
        })
        .await
        .expect("queued writes drain once every handle is gone");
        assert_eq!(count(&Connection::open(&path).expect("reopen")), 5);

        let exited_at = Instant::now() + PROMPT;
        while !capacity.is_closed() {
            assert!(Instant::now() < exited_at, "the writer loop never exited");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Queue slots are handed back as the writer takes jobs, so more writes
    /// than the queue holds go through one after another.
    #[tokio::test]
    async fn more_writes_than_the_queue_holds_all_go_through() {
        let config = BatchConfig {
            max_rows: 64,
            flush_interval: Duration::from_millis(5),
        };
        let writer = StoreWriter::spawn(test_conn(), config).expect("spawn");
        let total = QUEUE_CAPACITY as i64 + 64;

        tokio::time::timeout(PROMPT, async {
            let mut last = None;
            for v in 0..total {
                last = Some(writer.enqueue(insert(v)).await.expect("enqueue"));
            }
            let last = last.expect("at least one write");
            last.await.expect("acked").expect("last write commits");
        })
        .await
        .expect("queue slots are returned");
        let stored = writer.submit_returning(count_in).await.expect("count");
        assert_eq!(stored, total);
    }

    fn count_in(tx: &Transaction<'_>) -> rusqlite::Result<i64> {
        tx.query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
    }

    #[tokio::test]
    async fn submit_returning_hands_back_the_closure_value() {
        let writer = StoreWriter::spawn(test_conn(), BatchConfig::default()).expect("spawn");
        let id = writer
            .submit_returning(|tx| {
                tx.execute("INSERT INTO t (v) VALUES (7)", [])?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .expect("returning write");
        assert_eq!(id, 1);
    }

    #[tokio::test]
    async fn submit_returning_surfaces_closure_errors() {
        let writer = StoreWriter::spawn(test_conn(), BatchConfig::default()).expect("spawn");
        let result: Result<i64, StoreError> = writer
            .submit_returning(|tx| {
                tx.execute("INSERT INTO missing (v) VALUES (1)", [])
                    .map(|_| 1)
            })
            .await;
        assert!(matches!(result, Err(StoreError::WriteFailed(_))));
    }

    #[tokio::test]
    async fn submit_returning_fails_when_the_writer_is_gone() {
        let (sender, receiver) = mpsc::channel();
        drop(receiver);
        let writer = StoreWriter {
            sender,
            capacity: Arc::new(Semaphore::new(1)),
        };
        let result = writer.submit_returning(|_tx| Ok(1_i64)).await;
        assert!(matches!(result, Err(StoreError::WriterClosed)));
    }

    #[tokio::test]
    async fn waiting_for_a_slot_fails_once_the_writer_loop_is_gone() {
        let (sender, receiver) = mpsc::channel();
        let capacity = Arc::new(Semaphore::new(0));
        let writer = StoreWriter {
            sender,
            capacity: Arc::clone(&capacity),
        };
        drop(WriterLoop {
            conn: test_conn(),
            receiver,
            batch_config: BatchConfig::default(),
            capacity,
        });
        let result = tokio::time::timeout(PROMPT, writer.submit(insert(1)))
            .await
            .expect("a closed writer does not leave callers waiting");
        assert!(matches!(result, Err(StoreError::WriterClosed)));
    }
}
