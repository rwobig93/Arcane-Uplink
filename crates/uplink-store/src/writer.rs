//! Single-writer architecture: exactly one `Connection` in the whole
//! process ever opens the database for writing, owned by the internal
//! [`WriterLoop`] task. Every other component (repositories, rollup job,
//! retention job) submits write closures through [`StoreWriter::submit`]
//! instead of touching a connection directly - `open_writer_connection` in
//! `schema.rs` is the *only* crate-private constructor of a write
//! connection, so this invariant can't be bypassed from within the crate,
//! and the type is never exposed to callers outside it.
//!
//! Writes are batched into a single transaction, flushed whenever the batch
//! reaches [`BatchConfig::max_rows`] rows or [`BatchConfig::flush_interval`]
//! elapses since the oldest unflushed write in the batch - whichever comes
//! first. A write counts as one row unless it declares more (see
//! `StoreWriter::submit_rows`), so one multi-row write such as
//! `MetricsRepo::insert_samples` fills the batch by the rows it carries
//! rather than hiding them behind a single queue entry.

use std::time::Duration;

use rusqlite::{Connection, Transaction};
use tokio::sync::{mpsc, oneshot};

use crate::error::StoreError;

/// Batching policy for a [`StoreWriter`]. [`Default`] matches the item
/// brief exactly (500 rows / 1s); [`crate::config::StoreConfig`] exposes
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
/// can execute one or more statements atomically with the rest of its
/// batch. Boxed so [`StoreWriter::submit`] can accept any repository's
/// closure without the writer loop needing to know about domain types.
type WriteOp = Box<dyn FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static>;

enum Op {
    Write(WriteOp),
    /// `PRAGMA wal_checkpoint(TRUNCATE)`, run between transactions: SQLite
    /// rejects a checkpoint on a connection with an open write transaction.
    Checkpoint,
}

struct WriteJob {
    op: Op,
    /// Rows this job contributes towards [`BatchConfig::max_rows`].
    rows: usize,
    ack: oneshot::Sender<Result<(), StoreError>>,
}

/// Handle callers use to enqueue writes. Cheap to clone (an `mpsc::Sender`
/// clone) - every repository and background job holds one.
#[derive(Clone)]
pub struct StoreWriter {
    sender: mpsc::Sender<WriteJob>,
}

impl StoreWriter {
    /// Spawns the writer loop on the current tokio runtime, taking
    /// ownership of the already-opened, already-migrated write connection.
    pub(crate) fn spawn(conn: Connection, batch_config: BatchConfig) -> Self {
        // Bounded so a stalled writer applies backpressure to callers rather
        // than growing memory unboundedly.
        let (sender, receiver) = mpsc::channel(4096);
        tokio::spawn(
            WriterLoop {
                conn,
                receiver,
                batch_config,
            }
            .run(),
        );
        Self { sender }
    }

    /// Enqueues a write, returning as soon as it is in the channel (this
    /// only awaits backpressure, i.e. the channel having free capacity -
    /// not the write's batch actually committing) together with a receiver
    /// ("ack") that resolves once its batch commits (or fails). Enqueue
    /// order for a single `StoreWriter` handle called from a single task is
    /// preserved (the underlying `mpsc::Sender::send` calls happen in
    /// program order), which is what makes this usable as a low-level
    /// primitive for high-throughput callers that want to pipeline many
    /// writes without paying a full commit round trip per write - enqueue
    /// everything, then await only the *last* ack as a completion barrier
    /// for everything enqueued before it.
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
        let (ack_tx, ack_rx) = oneshot::channel();
        self.sender
            .send(WriteJob {
                op,
                rows,
                ack: ack_tx,
            })
            .await
            .map_err(|_| StoreError::WriterClosed)?;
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

    /// Enqueues a write and awaits its batch's commit (or the error that
    /// aborted it). Returning a future lets callers await durability when
    /// they need it (most repository methods do exactly this). Shares
    /// [`Self::enqueue`]'s queue and ordering; callers that want to pipeline many writes without
    /// waiting on each one's commit should use `enqueue` directly instead.
    pub async fn submit<F>(&self, op: F) -> Result<(), StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
    {
        self.submit_rows(1, op).await
    }

    /// [`Self::submit`] for a write that produces a value, handed back once
    /// its batch has committed. Shares `submit`'s batching and error
    /// semantics; a value is never returned for a write whose batch failed.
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

struct WriterLoop {
    conn: Connection,
    receiver: mpsc::Receiver<WriteJob>,
    batch_config: BatchConfig,
}

impl WriterLoop {
    async fn run(mut self) {
        let mut batch: Vec<WriteJob> = Vec::with_capacity(self.batch_config.max_rows);
        let mut batch_rows = 0usize;
        // Set the moment the first job lands in an otherwise-empty batch,
        // and cleared on every flush - so the interval is measured from
        // "how long has the oldest queued write been waiting", not reset by
        // every subsequent arrival (a steady trickle of writes must still
        // get flushed at least once per `flush_interval`).
        let mut deadline: Option<tokio::time::Instant> = None;

        loop {
            let job = match deadline {
                Some(when) => {
                    tokio::select! {
                        biased;
                        maybe_job = self.receiver.recv() => maybe_job,
                        () = tokio::time::sleep_until(when) => {
                            Self::flush(&mut self.conn, &mut batch);
                            batch_rows = 0;
                            deadline = None;
                            continue;
                        }
                    }
                }
                None => self.receiver.recv().await,
            };

            match job {
                Some(job) => {
                    if batch.is_empty() {
                        deadline =
                            Some(tokio::time::Instant::now() + self.batch_config.flush_interval);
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
                    // Sender side dropped (Store dropped): flush whatever
                    // remains, then exit.
                    Self::flush(&mut self.conn, &mut batch);
                    return;
                }
            }
        }
    }

    /// Runs queued writes in one transaction per run between checkpoints and
    /// acks each write with its transaction's commit (or first-error)
    /// result; checkpoints run between those transactions. Exposed as an
    /// associated function (taking `&mut Connection` directly) so
    /// batching/flush semantics are testable without spinning up the full
    /// tokio loop.
    fn flush(conn: &mut Connection, batch: &mut Vec<WriteJob>) {
        let mut jobs = std::mem::take(batch).into_iter().peekable();
        while jobs.peek().is_some() {
            let mut writes = Vec::new();
            while let Some(job) = jobs.next_if(|job| matches!(job.op, Op::Write(_))) {
                writes.push(job);
            }
            Self::commit(conn, writes);
            if let Some(job) = jobs.next() {
                let result = conn
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_row| Ok(()))
                    .map_err(StoreError::from);
                let _ = job.ack.send(result);
            }
        }
    }

    fn commit(conn: &mut Connection, jobs: Vec<WriteJob>) {
        if jobs.is_empty() {
            return;
        }
        let tx = match conn.transaction() {
            Ok(tx) => tx,
            Err(err) => {
                let message = err.to_string();
                for job in jobs {
                    let _ = job.ack.send(Err(StoreError::WriteFailed(message.clone())));
                }
                return;
            }
        };

        let mut acks = Vec::with_capacity(jobs.len());
        let mut first_err: Option<String> = None;
        for job in jobs {
            if let (None, Op::Write(op)) = (&first_err, job.op) {
                if let Err(err) = op(&tx) {
                    first_err = Some(err.to_string());
                }
            }
            acks.push(job.ack);
        }

        let result = match first_err {
            Some(message) => Err(message),
            None => tx.commit().map_err(|e| e.to_string()),
        };

        for ack in acks {
            let outcome = match &result {
                Ok(()) => Ok(()),
                Err(message) => Err(StoreError::WriteFailed(message.clone())),
            };
            // Best-effort ack: a dropped receiver (caller no longer
            // interested) is not itself a store failure.
            let _ = ack.send(outcome);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER NOT NULL)",
            [],
        )
        .expect("create table");
        conn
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
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .expect("count rows");
        assert_eq!(count, 3);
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

    fn insert_job(v: i64, ack: oneshot::Sender<Result<(), StoreError>>) -> WriteJob {
        WriteJob {
            op: Op::Write(Box::new(move |tx| {
                tx.execute("INSERT INTO t (v) VALUES (?1)", params![v])?;
                Ok(())
            })),
            rows: 1,
            ack,
        }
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
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .expect("count rows");
        assert_eq!(count, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn batch_flushes_on_size_threshold_without_waiting_for_interval() {
        let conn = test_conn();
        let config = BatchConfig::default();
        let writer = StoreWriter::spawn(conn, config);

        // One below the threshold: none of these should need the interval
        // to fire to be observable once the threshold-triggering write
        // lands, since they all land in the same batch.
        let mut handles = Vec::new();
        for i in 0..config.max_rows {
            let writer = writer.clone();
            handles.push(tokio::spawn(async move {
                writer
                    .submit(move |tx| {
                        tx.execute("INSERT INTO t (v) VALUES (?1)", params![i as i64])?;
                        Ok(())
                    })
                    .await
            }));
        }
        // All acks should resolve without needing to advance the paused
        // clock at all, because the batch hit `max_rows`.
        for handle in handles {
            handle.await.expect("task join").expect("write ack");
        }
    }

    /// One write carrying a full batch's worth of rows must commit as soon as
    /// it is queued. Counting it as a single queue entry instead left a
    /// multi-row `insert_samples` waiting out the flush interval (and let
    /// hundreds of such writes pile into one oversized transaction). The
    /// paused clock auto-advances while the writer idles, so the check is
    /// that no virtual time passed, not merely that the ack arrived.
    #[tokio::test(start_paused = true)]
    async fn a_write_declaring_max_rows_flushes_without_waiting_for_interval() {
        let conn = test_conn();
        let config = BatchConfig::default();
        let writer = StoreWriter::spawn(conn, config);

        let queued_at = tokio::time::Instant::now();
        let rows = config.max_rows;
        writer
            .submit_rows(rows, move |tx| {
                let mut stmt = tx.prepare_cached("INSERT INTO t (v) VALUES (?1)")?;
                for i in 0..rows {
                    stmt.execute(params![i as i64])?;
                }
                Ok(())
            })
            .await
            .expect("write ack");
        assert!(
            queued_at.elapsed() < config.flush_interval,
            "a write declaring max_rows waited {:?} for the flush interval",
            queued_at.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn submit_returning_hands_back_the_closure_value() {
        let writer = StoreWriter::spawn(test_conn(), BatchConfig::default());
        let id = writer
            .submit_returning(|tx| {
                tx.execute("INSERT INTO t (v) VALUES (7)", [])?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .expect("returning write");
        assert_eq!(id, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn submit_returning_surfaces_closure_errors() {
        let writer = StoreWriter::spawn(test_conn(), BatchConfig::default());
        let result: Result<i64, StoreError> = writer
            .submit_returning(|tx| {
                tx.execute("INSERT INTO missing (v) VALUES (1)", [])
                    .map(|_| 1)
            })
            .await;
        assert!(matches!(result, Err(StoreError::WriteFailed(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn submit_returning_fails_when_the_writer_is_gone() {
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);
        let writer = StoreWriter { sender };
        let result = writer.submit_returning(|_tx| Ok(1_i64)).await;
        assert!(matches!(result, Err(StoreError::WriterClosed)));
    }

    #[tokio::test(start_paused = true)]
    async fn batch_flushes_on_interval_when_below_size_threshold() {
        let conn = test_conn();
        let config = BatchConfig::default();
        let writer = StoreWriter::spawn(conn, config);

        let ack = writer.submit(|tx| {
            tx.execute("INSERT INTO t (v) VALUES (42)", [])?;
            Ok(())
        });
        // Advance the paused clock past `flush_interval` so the
        // interval-based flush path fires even though only one row is
        // queued.
        tokio::time::advance(config.flush_interval + Duration::from_millis(50)).await;
        ack.await.expect("write ack after interval flush");
    }
}
