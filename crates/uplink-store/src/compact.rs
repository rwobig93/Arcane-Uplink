//! Full `VACUUM` of the store: converts a store created before incremental
//! auto-vacuum to `auto_vacuum = INCREMENTAL`, so retention can hand free
//! pages back to the file system from then on, and shrinks the file to its
//! live data.
//!
//! The mode of a database that already has pages only changes through a full
//! `VACUUM`, which rewrites the whole file: it needs about twice the file in
//! free disk (a temporary copy plus the rewritten pages in the WAL) and holds
//! the write lock until it ends. It cannot run inside a transaction, so it
//! runs on the writer connection between batches (see
//! [`StoreWriter::run_exclusive`]) and writes queued meanwhile wait for it.
//!
//! [`Compactor::startup`] converts small stores while the store opens, before
//! the writer takes any job; [`Compactor::on_demand`] compacts a running store
//! of any size when the user asks.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::error::StoreError;
use crate::writer::StoreWriter;

/// Largest file [`Compactor::startup`] converts: at this size the rewrite
/// stays within a few seconds of agent start.
pub const STARTUP_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Free disk a compaction needs, as a multiple of the database file.
pub const FREE_SPACE_FACTOR: u64 = 2;

/// `PRAGMA auto_vacuum` value of a store that returns free pages on request.
const AUTO_VACUUM_INCREMENTAL: i64 = 2;

/// Free bytes on the volume holding a directory, `None` when the system does
/// not say.
pub type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Where a compaction is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactPhase {
    /// Queued behind the writes ahead of it.
    Waiting,
    /// Measuring the file and the free disk.
    Checking,
    /// Rewriting the database.
    Compacting,
    /// Writing the rewritten pages back into the file.
    Finishing,
}

/// What one compaction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactOutcome {
    Compacted(CompactReport),
    /// The store already returns free pages, so the startup conversion has
    /// nothing to do.
    NotNeeded,
    /// The file is over the limit of an automatic compaction.
    TooLarge {
        file_bytes: u64,
        limit_bytes: u64,
    },
    /// Less free disk than [`FREE_SPACE_FACTOR`] times the file;
    /// `available_bytes` is `None` when the free space could not be read.
    LowDisk {
        needed_bytes: u64,
        available_bytes: Option<u64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactReport {
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub took: Duration,
    /// Whether the store now returns free pages to the file system.
    pub incremental: bool,
}

/// Runs a full `VACUUM` once its preconditions hold.
#[derive(Clone)]
pub struct Compactor {
    /// Larger files are left alone; `None` compacts any size.
    max_file_bytes: Option<u64>,
    /// Only stores that do not yet return free pages are compacted.
    convert_only: bool,
    free_space: FreeSpace,
}

impl std::fmt::Debug for Compactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compactor")
            .field("max_file_bytes", &self.max_file_bytes)
            .field("convert_only", &self.convert_only)
            .finish_non_exhaustive()
    }
}

impl Compactor {
    /// Converts a store that does not return free pages yet, when its file is
    /// at most [`STARTUP_MAX_FILE_BYTES`].
    pub fn startup(free_space: FreeSpace) -> Self {
        Self {
            max_file_bytes: Some(STARTUP_MAX_FILE_BYTES),
            convert_only: true,
            free_space,
        }
    }

    /// Compacts a store of any size and mode.
    pub fn on_demand(free_space: FreeSpace) -> Self {
        Self {
            max_file_bytes: None,
            convert_only: false,
            free_space,
        }
    }

    pub(crate) fn free_space(&self) -> &FreeSpace {
        &self.free_space
    }

    /// Replaces the file size limit; `None` compacts any size.
    pub fn with_max_file_bytes(mut self, limit: Option<u64>) -> Self {
        self.max_file_bytes = limit;
        self
    }

    /// Compacts a running store on its writer thread. Writes queued before
    /// it commit first; writes queued while it runs wait and commit after it.
    /// `progress` sees each [`CompactPhase`] in order.
    pub async fn compact(
        &self,
        writer: &StoreWriter,
        db_path: &Path,
        progress: impl Fn(CompactPhase) + Send + Sync + 'static,
    ) -> Result<CompactOutcome, StoreError> {
        progress(CompactPhase::Waiting);
        let compactor = self.clone();
        let db_path = db_path.to_path_buf();
        writer
            .run_exclusive(move |conn| compactor.run(conn, &db_path, &progress))
            .await
    }

    /// Checks the store, then rewrites it. Runs on a connection with no open
    /// transaction.
    pub(crate) fn run(
        &self,
        conn: &Connection,
        db_path: &Path,
        progress: &dyn Fn(CompactPhase),
    ) -> Result<CompactOutcome, StoreError> {
        progress(CompactPhase::Checking);
        let mode = auto_vacuum(conn)?;
        if self.convert_only && mode == AUTO_VACUUM_INCREMENTAL {
            return Ok(CompactOutcome::NotNeeded);
        }
        checkpoint(conn)?;
        let bytes_before = file_bytes(db_path)?;
        if let Some(limit_bytes) = self.max_file_bytes.filter(|limit| bytes_before > *limit) {
            return Ok(CompactOutcome::TooLarge {
                file_bytes: bytes_before,
                limit_bytes,
            });
        }
        let needed_bytes = bytes_before.saturating_mul(FREE_SPACE_FACTOR);
        let folder = db_path.parent().unwrap_or_else(|| Path::new("."));
        let available_bytes = (self.free_space)(folder);
        if available_bytes.is_none_or(|available| available < needed_bytes) {
            return Ok(CompactOutcome::LowDisk {
                needed_bytes,
                available_bytes,
            });
        }
        // SQLite builds the VACUUM copy in its temp directory, which is often
        // a small RAM-backed volume apart from the database folder.
        let temp_available = (self.free_space)(&std::env::temp_dir());
        if temp_available.is_none_or(|available| available < bytes_before) {
            return Ok(CompactOutcome::LowDisk {
                needed_bytes: bytes_before,
                available_bytes: temp_available,
            });
        }

        progress(CompactPhase::Compacting);
        let started = Instant::now();
        if mode != AUTO_VACUUM_INCREMENTAL {
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        }
        conn.execute_batch("VACUUM")?;
        progress(CompactPhase::Finishing);
        checkpoint(conn)?;
        Ok(CompactOutcome::Compacted(CompactReport {
            bytes_before,
            bytes_after: file_bytes(db_path)?,
            took: started.elapsed(),
            incremental: auto_vacuum(conn)? == AUTO_VACUUM_INCREMENTAL,
        }))
    }
}

/// Whether the database returns free pages to the file system on request.
pub(crate) fn reclaims_free_pages(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(auto_vacuum(conn)? == AUTO_VACUUM_INCREMENTAL)
}

fn auto_vacuum(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
}

/// Moves the WAL into the file and truncates it, so the file size is the
/// whole database. A checkpoint a reader holds back is not an error; the
/// file then shrinks at a later one.
fn checkpoint(conn: &Connection) -> rusqlite::Result<()> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_row| Ok(()))
}

fn file_bytes(db_path: &Path) -> Result<u64, StoreError> {
    Ok(std::fs::metadata(db_path)?.len())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use rusqlite::params;
    use tempfile::tempdir;

    use super::*;
    use crate::config::StoreConfig;
    use crate::Store;

    const PLENTY: u64 = u64::MAX;

    fn free(bytes: Option<u64>) -> FreeSpace {
        Arc::new(move |_| bytes)
    }

    /// A store written before incremental auto-vacuum: pages exist before the
    /// writer connection first opens it.
    fn legacy_store(path: &Path) {
        let conn = Connection::open(path).expect("open");
        conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE legacy_marker (x);")
            .expect("write an existing store");
    }

    /// Fills the store and deletes most of it, leaving free pages behind.
    async fn fill_and_delete(store: &Store) {
        store
            .writer()
            .submit(|tx| {
                for i in 0..2_000 {
                    tx.execute(
                        "INSERT INTO settings (key, value, updated_at_unix_ms) VALUES (?1, ?2, 0)",
                        params![format!("filler{i}"), vec![7u8; 2_000]],
                    )?;
                }
                Ok(())
            })
            .await
            .expect("fill");
        store
            .writer()
            .submit(|tx| {
                tx.execute("DELETE FROM settings WHERE key LIKE 'filler%'", [])
                    .map(drop)
            })
            .await
            .expect("delete");
        store.writer().checkpoint().await.expect("checkpoint");
    }

    fn reader_i64(store: &Store, sql: &str) -> i64 {
        store
            .reader_for_test()
            .query_row(sql, [], |row| row.get(0))
            .expect("read pragma")
    }

    fn len(path: &Path) -> u64 {
        std::fs::metadata(path).expect("metadata").len()
    }

    /// A pre-incremental store converts at open, and from then on retention
    /// shrinks the file by the pages it frees.
    #[tokio::test]
    async fn a_legacy_store_converts_at_open_and_then_shrinks_after_deletes() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        legacy_store(&path);
        {
            let store = Store::open(StoreConfig::at_path(&path))
                .await
                .expect("open");
            assert_eq!(reader_i64(&store, "PRAGMA auto_vacuum"), 0);
            fill_and_delete(&store).await;
        }
        let before = len(&path);

        let (store, outcome) = Store::open_with_compaction(
            StoreConfig::at_path(&path),
            &Compactor::startup(free(Some(PLENTY))),
        )
        .await
        .expect("open with compaction");
        let report = match outcome.expect("compaction runs") {
            CompactOutcome::Compacted(report) => report,
            other => panic!("expected a compaction, got {other:?}"),
        };
        assert!(report.incremental);
        assert_eq!(report.bytes_before, before);
        assert!(report.bytes_after < before / 2, "{report:?}");
        assert_eq!(len(&path), report.bytes_after);
        assert_eq!(
            reader_i64(&store, "PRAGMA auto_vacuum"),
            AUTO_VACUUM_INCREMENTAL
        );
        assert_eq!(reader_i64(&store, "PRAGMA freelist_count"), 0);

        fill_and_delete(&store).await;
        let filled = len(&path);
        assert!(reader_i64(&store, "PRAGMA freelist_count") > 100);
        let reclaimed = crate::retention::RetentionJob::new(store.config())
            .reclaim_free_pages(store.writer())
            .await
            .expect("reclaim");
        store.writer().checkpoint().await.expect("checkpoint");
        assert!(reclaimed > 100, "{reclaimed} pages reclaimed");
        assert!(len(&path) < filled / 2, "{filled} -> {}", len(&path));
    }

    #[tokio::test]
    async fn a_store_that_already_reclaims_is_left_alone_at_open() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        drop(
            Store::open(StoreConfig::at_path(&path))
                .await
                .expect("create"),
        );
        let (_store, outcome) = Store::open_with_compaction(
            StoreConfig::at_path(&path),
            &Compactor::startup(free(Some(PLENTY))),
        )
        .await
        .expect("open");
        assert_eq!(outcome.expect("checked"), CompactOutcome::NotNeeded);
    }

    #[tokio::test]
    async fn an_oversized_or_short_of_disk_store_is_skipped_without_error() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        legacy_store(&path);
        let store = Store::open(StoreConfig::at_path(&path))
            .await
            .expect("migrate");
        store.writer().checkpoint().await.expect("checkpoint");
        let size = len(&path);
        drop(store);

        let too_small = Compactor::startup(free(Some(PLENTY))).with_max_file_bytes(Some(size - 1));
        let (store, outcome) = Store::open_with_compaction(StoreConfig::at_path(&path), &too_small)
            .await
            .expect("an oversized store still opens");
        assert_eq!(
            outcome.expect("checked"),
            CompactOutcome::TooLarge {
                file_bytes: size,
                limit_bytes: size - 1
            }
        );
        assert_eq!(reader_i64(&store, "PRAGMA auto_vacuum"), 0);
        drop(store);

        for available in [Some(2 * size - 1), None] {
            let short = Compactor::startup(free(available));
            let (store, outcome) = Store::open_with_compaction(StoreConfig::at_path(&path), &short)
                .await
                .expect("a store short of disk still opens");
            assert_eq!(
                outcome.expect("checked"),
                CompactOutcome::LowDisk {
                    needed_bytes: 2 * size,
                    available_bytes: available
                }
            );
            assert_eq!(reader_i64(&store, "PRAGMA auto_vacuum"), 0);
        }
    }

    /// On demand, the compaction runs on the writer between batches: writes
    /// queued before it are in the file it rewrites, writes queued while it
    /// runs wait and commit after it, and its phases arrive in order.
    #[tokio::test]
    async fn on_demand_compaction_pauses_the_writer_and_keeps_queued_writes() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        legacy_store(&path);
        let store = Store::open(StoreConfig::at_path(&path))
            .await
            .expect("open");
        fill_and_delete(&store).await;
        let writer = store.writer();

        let mut acks = Vec::new();
        for i in 0..5 {
            acks.push(
                writer
                    .enqueue(move |tx| {
                        tx.execute(
                            "INSERT INTO settings (key, value, updated_at_unix_ms) VALUES (?1, x'00', 0)",
                            params![format!("before{i}")],
                        )
                        .map(drop)
                    })
                    .await
                    .expect("enqueue"),
            );
        }

        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&phases);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let compactor = Compactor::on_demand(free(Some(PLENTY)));
        let compaction = compactor.compact(writer, &path, move |phase| {
            seen.lock().expect("phases").push(phase);
            if phase == CompactPhase::Compacting {
                release_rx
                    .lock()
                    .expect("gate")
                    .recv_timeout(Duration::from_secs(10))
                    .expect("released");
            }
        });
        let queued_during = async {
            while !phases
                .lock()
                .expect("phases")
                .contains(&CompactPhase::Compacting)
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut during = Vec::new();
            for i in 0..5 {
                during.push(
                    writer
                        .enqueue(move |tx| {
                            tx.execute(
                                "INSERT INTO settings (key, value, updated_at_unix_ms) VALUES (?1, x'00', 0)",
                                params![format!("during{i}")],
                            )
                            .map(drop)
                        })
                        .await
                        .expect("enqueue while compacting"),
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            let stored: i64 = store
                .reader_for_test()
                .query_row(
                    "SELECT COUNT(*) FROM settings WHERE key LIKE 'during%'",
                    [],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(stored, 0, "writes wait while the compaction runs");
            release_tx.send(()).expect("release");
            during
        };
        let (outcome, during) = tokio::join!(compaction, queued_during);

        let report = match outcome.expect("compaction runs") {
            CompactOutcome::Compacted(report) => report,
            other => panic!("expected a compaction, got {other:?}"),
        };
        assert!(report.incremental);
        assert!(report.bytes_after < report.bytes_before, "{report:?}");
        assert_eq!(
            *phases.lock().expect("phases"),
            [
                CompactPhase::Waiting,
                CompactPhase::Checking,
                CompactPhase::Compacting,
                CompactPhase::Finishing
            ]
        );
        for ack in acks.into_iter().chain(during) {
            ack.await.expect("acked").expect("queued write commits");
        }
        let kept: i64 = store
            .reader_for_test()
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE key LIKE 'before%' OR key LIKE 'during%'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(kept, 10);
    }

    #[tokio::test]
    async fn a_short_temp_directory_skips_the_compaction() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        legacy_store(&path);
        let store = Store::open(StoreConfig::at_path(&path))
            .await
            .expect("open");
        let temp = std::env::temp_dir();
        let folder = path.parent().expect("parent").to_path_buf();
        assert_ne!(temp, folder);
        let free_space: FreeSpace =
            Arc::new(move |p| Some(if p == folder.as_path() { PLENTY } else { 0 }));
        let outcome = Compactor::on_demand(free_space)
            .compact(store.writer(), &path, |_| {})
            .await
            .expect("checked");
        assert!(
            matches!(
                outcome,
                CompactOutcome::LowDisk {
                    available_bytes: Some(0),
                    ..
                }
            ),
            "{outcome:?}"
        );
        assert_eq!(reader_i64(&store, "PRAGMA auto_vacuum"), 0);
    }

    #[tokio::test]
    async fn on_demand_compaction_refuses_low_disk_and_leaves_the_store_as_it_was() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        legacy_store(&path);
        let store = Store::open(StoreConfig::at_path(&path))
            .await
            .expect("open");
        let phases = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&phases);
        let outcome = Compactor::on_demand(free(Some(0)))
            .compact(store.writer(), &path, move |phase| {
                seen.lock().expect("phases").push(phase)
            })
            .await
            .expect("checked");
        assert!(matches!(
            outcome,
            CompactOutcome::LowDisk {
                available_bytes: Some(0),
                ..
            }
        ));
        assert_eq!(
            *phases.lock().expect("phases"),
            [CompactPhase::Waiting, CompactPhase::Checking]
        );
        assert_eq!(reader_i64(&store, "PRAGMA auto_vacuum"), 0);
        store
            .writer()
            .submit(|tx| {
                tx.execute("INSERT INTO legacy_marker VALUES (1)", [])
                    .map(drop)
            })
            .await
            .expect("the writer carries on");
    }
}
