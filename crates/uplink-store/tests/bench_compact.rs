//! Compaction benchmark: builds a store created before incremental
//! auto-vacuum (`auto_vacuum = 0`) of a target size, frees a fifth of it, then
//! times a full compaction through the running writer.
//!
//! Ignored by default; run explicitly with:
//! `cargo test --release -p uplink-store --test bench_compact -- --ignored --nocapture`
//!
//! `STORE_BENCH_COMPACT_MIB` lists the file sizes to time, comma-separated
//! (default `100,256`).

use std::path::Path;
use std::sync::Arc;

use rusqlite::{params, Connection};
use uplink_store::compact::{CompactOutcome, Compactor};
use uplink_store::{Store, StoreConfig};

const MIB: u64 = 1024 * 1024;
const SERIES: i64 = 200;

fn sizes() -> Vec<u64> {
    std::env::var("STORE_BENCH_COMPACT_MIB")
        .unwrap_or_else(|_| "100,256".into())
        .split(',')
        .filter_map(|size| size.trim().parse().ok())
        .collect()
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// Fills `samples_raw` one second per series at a time until the file
/// reaches `target` bytes, then deletes the oldest fifth.
fn seed(path: &Path, target: u64) {
    let mut conn = Connection::open(path).expect("open seed connection");
    conn.execute_batch("PRAGMA synchronous = OFF")
        .expect("pragma");
    {
        let tx = conn.transaction().expect("series transaction");
        for id in 1..=SERIES {
            tx.execute(
                "INSERT INTO series_metadata (id, pillar, series_name, series_kind, created_at_unix_ms)
                 VALUES (?1, 'bench', ?2, 'gauge', 0)",
                params![id, format!("series{id}")],
            )
            .expect("series");
        }
        tx.commit().expect("commit series");
    }
    let mut ts = 0i64;
    while file_bytes(path) < target {
        let tx = conn.transaction().expect("samples transaction");
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (?1, ?2, ?3)",
                )
                .expect("prepare");
            for _ in 0..600 {
                for id in 1..=SERIES {
                    insert
                        .execute(params![id, ts, (ts % 997) as f64 * 0.5])
                        .expect("sample");
                }
                ts += 1000;
            }
        }
        tx.commit().expect("commit samples");
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .expect("checkpoint");
    }
    conn.execute(
        "DELETE FROM samples_raw WHERE ts_unix_ms < ?1",
        params![ts / 5],
    )
    .expect("free a fifth");
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .expect("checkpoint");
}

#[tokio::test]
#[ignore = "benchmark; builds stores of hundreds of MiB"]
async fn time_compaction_by_file_size() {
    for target_mib in sizes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.db");
        {
            let conn = Connection::open(&path).expect("open");
            conn.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE legacy_marker (x);")
                .expect("write a store created before incremental auto-vacuum");
        }
        drop(
            Store::open(StoreConfig::at_path(&path))
                .await
                .expect("migrate"),
        );
        seed(&path, target_mib * MIB);

        let store = Store::open(StoreConfig::at_path(&path))
            .await
            .expect("open");
        assert!(!store.reclaims_free_pages().expect("mode"));
        let compactor = Compactor::on_demand(Arc::new(|_: &Path| Some(u64::MAX)));
        let outcome = store.compact(&compactor, |_| {}).await.expect("compact");
        let CompactOutcome::Compacted(report) = outcome else {
            panic!("expected a compaction, got {outcome:?}");
        };
        assert!(report.incremental);
        println!(
            "compact {target_mib} MiB target: {:.1} MiB -> {:.1} MiB in {:.2} s",
            report.bytes_before as f64 / MIB as f64,
            report.bytes_after as f64 / MIB as f64,
            report.took.as_secs_f64()
        );
    }
}
