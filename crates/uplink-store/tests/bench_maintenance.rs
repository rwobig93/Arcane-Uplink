//! Maintenance-job benchmark: seeds a store, then times the rollup, retention
//! and size-cap jobs through the real writer while an ingest probe measures
//! how long a one-sample write waits behind them.
//!
//! Ignored by default; run explicitly with:
//! `cargo test --release -p uplink-store --test bench_maintenance -- --ignored --nocapture`
//!
//! ## Size
//!
//! The default seed finishes in a few minutes. Environment variables scale it:
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `STORE_BENCH_SERIES` | 100 | series in `series_metadata` |
//! | `STORE_BENCH_RAW_HOURS` | 2 | hours of 1 s `samples_raw` |
//! | `STORE_BENCH_1M_DAYS` | 2 | days of `rollup_1m` |
//! | `STORE_BENCH_1H_DAYS` | 30 | days of `rollup_1h` |
//!
//! A large store of 500 series, 26 h raw, 31 d `rollup_1m` and 366 d `rollup_1h` (about
//! 2.7 GB) is `STORE_BENCH_SERIES=500 STORE_BENCH_RAW_HOURS=26 STORE_BENCH_1M_DAYS=31
//! STORE_BENCH_1H_DAYS=366`.
//!
//! ## What runs
//!
//! 1. Seed through the writer (series, then bounded transactions per table).
//! 2. Rollup: `compute_minute_bucket` for every minute of the raw span, then
//!    `compute_hour_bucket` for every hour of the `rollup_1m` span.
//! 3. Retention: [`RetentionJob::run_once`] with windows at 90% of each seeded
//!    span and no size cap.
//! 4. Size cap: [`RetentionJob::enforce_size_cap`] with the cap `STORE_BENCH_CAP_TRIM_MIB`
//!    (default 1) below the file size left after retention, stopped after
//!    `STORE_BENCH_CAP_TIMEOUT_S` (default 90) if the file never reaches it.
//!
//! Each job runs with a probe that writes one sample every 50 ms and records
//! the longest wait. The writer flushes a lone write after its batch interval,
//! so the idle baseline (the first line) is the floor for the probe numbers.
//! Finally `EXPLAIN QUERY PLAN` is printed for every maintenance statement;
//! a `SCAN` of a large table is flagged.

mod common;

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{params, params_from_iter, Connection, OpenFlags};
use uplink_core::time::Timestamp;
use uplink_store::repos::metrics::{MetricsRepo, Sample};
use uplink_store::retention::{RetentionJob, RetentionStats};
use uplink_store::rollup::RollupJob;
use uplink_store::{Store, StoreConfig};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;
const PROBE_INTERVAL: Duration = Duration::from_millis(50);

fn env_i64(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn from_ms(ms: i64) -> Timestamp {
    Timestamp::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).expect("timestamp in range")
}

fn now_ms() -> i64 {
    (uplink_core::time::now().unix_timestamp_nanos() / 1_000_000) as i64
}

struct Seed {
    series: i64,
    raw_hours: i64,
    rollup_1m_days: i64,
    rollup_1h_days: i64,
    /// Hour-aligned end of every seeded span.
    end_ms: i64,
}

impl Seed {
    fn from_env() -> Self {
        Self {
            series: env_i64("STORE_BENCH_SERIES", 100),
            raw_hours: env_i64("STORE_BENCH_RAW_HOURS", 2),
            rollup_1m_days: env_i64("STORE_BENCH_1M_DAYS", 2),
            rollup_1h_days: env_i64("STORE_BENCH_1H_DAYS", 30),
            end_ms: now_ms() / HOUR_MS * HOUR_MS,
        }
    }

    fn raw_start_ms(&self) -> i64 {
        self.end_ms - self.raw_hours * HOUR_MS
    }

    fn rollup_1m_start_ms(&self) -> i64 {
        self.end_ms - self.rollup_1m_days * DAY_MS
    }

    fn rollup_1h_start_ms(&self) -> i64 {
        self.end_ms - self.rollup_1h_days * DAY_MS
    }

    /// Retention windows cut off 10% of each seeded span.
    fn config(&self, db_path: std::path::PathBuf) -> StoreConfig {
        let mut config = StoreConfig::at_path(db_path);
        let window = |ms: i64| Duration::from_millis((ms / 10 * 9) as u64);
        config.raw_retention = window(self.raw_hours * HOUR_MS);
        config.rollup_1m_retention = window(self.rollup_1m_days * DAY_MS);
        config.rollup_1h_retention = window(self.rollup_1h_days * DAY_MS);
        config
    }

    async fn write(&self, store: &Store) {
        let created = now_ms();
        let series = self.series;
        store
            .writer()
            .submit(move |tx| {
                for i in 0..series {
                    tx.execute(
                        "INSERT INTO series_metadata (pillar, app_identity_id, series_name, series_kind, unit, created_at_unix_ms)
                         VALUES ('bench', NULL, ?1, 'gauge', NULL, ?2)",
                        params![format!("synthetic_{i}"), created],
                    )?;
                }
                Ok(())
            })
            .await
            .expect("create series");

        // One transaction per hour of raw samples, per day of minute rollups
        // and per 30 days of hour rollups keeps each commit bounded.
        let mut hour = self.raw_start_ms();
        while hour < self.end_ms {
            let start = hour;
            store
                .writer()
                .submit(move |tx| {
                    tx.execute(
                        "INSERT INTO samples_raw (series_id, ts_unix_ms, value)
                         SELECT s.id, ?1 + t.n * 1000, (s.id * 7 + t.n) % 100
                         FROM series_metadata s,
                              (WITH RECURSIVE c(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < 3599) SELECT n FROM c) t",
                        params![start],
                    )?;
                    Ok(())
                })
                .await
                .expect("seed samples_raw");
            hour += HOUR_MS;
        }

        self.seed_rollup(
            store,
            "rollup_1m",
            self.rollup_1m_start_ms(),
            DAY_MS,
            MINUTE_MS,
        )
        .await;
        self.seed_rollup(
            store,
            "rollup_1h",
            self.rollup_1h_start_ms(),
            30 * DAY_MS,
            HOUR_MS,
        )
        .await;
    }

    async fn seed_rollup(
        &self,
        store: &Store,
        table: &'static str,
        from: i64,
        chunk: i64,
        step: i64,
    ) {
        let mut start = from;
        while start < self.end_ms {
            let chunk_end = (start + chunk).min(self.end_ms);
            let buckets = (chunk_end - start) / step;
            store
                .writer()
                .submit(move |tx| {
                    tx.execute(
                        &format!(
                            "INSERT INTO {table} (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
                             SELECT s.id, ?1 + t.n * ?2, 0.0, 99.0, (s.id + t.n) % 100, (s.id * 3 + t.n) % 100
                             FROM series_metadata s,
                                  (WITH RECURSIVE c(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM c WHERE n < ?3 - 1) SELECT n FROM c) t"
                        ),
                        params![start, step, buckets],
                    )?;
                    Ok(())
                })
                .await
                .expect("seed rollup table");
            start = chunk_end;
        }
    }
}

struct ProbeStats {
    max_wait: Duration,
    writes: u64,
}

/// Runs `job` while a task writes one sample every [`PROBE_INTERVAL`],
/// returning the job's result, its wall time and CPU, and the probe's longest
/// wait for a write to commit.
async fn with_probe<T>(
    metrics: &MetricsRepo,
    next_ts_ms: &Arc<AtomicI64>,
    job: impl Future<Output = T>,
) -> (T, Duration, common::CpuTimes, ProbeStats) {
    let stop = Arc::new(AtomicBool::new(false));
    let probe = {
        let metrics = metrics.clone();
        let stop = stop.clone();
        let next_ts_ms = next_ts_ms.clone();
        tokio::spawn(async move {
            let mut stats = ProbeStats {
                max_wait: Duration::ZERO,
                writes: 0,
            };
            while !stop.load(Ordering::Relaxed) {
                let ts = from_ms(next_ts_ms.fetch_add(1, Ordering::Relaxed));
                let started = Instant::now();
                let write = metrics
                    .insert_samples(vec![Sample {
                        series_id: 1,
                        ts,
                        value: 1.0,
                    }])
                    .await
                    .expect("probe write commits");
                assert!(write.is_complete());
                stats.max_wait = stats.max_wait.max(started.elapsed());
                stats.writes += 1;
                tokio::time::sleep(PROBE_INTERVAL).await;
            }
            stats
        })
    };

    let cpu_before = common::CpuTimes::now();
    let started = Instant::now();
    let result = job.await;
    let elapsed = started.elapsed();
    let cpu = common::CpuTimes::now().since(cpu_before);
    stop.store(true, Ordering::Relaxed);
    let stats = probe.await.expect("probe task");
    (result, elapsed, cpu, stats)
}

fn report(
    label: &str,
    elapsed: Duration,
    cpu: common::CpuTimes,
    probe: &ProbeStats,
    db_path: &Path,
) {
    let (live, file) = sizes(db_path);
    println!(
        "bench_maintenance: {label}: {:.2}s wall, {cpu}; probe max wait {:.3}s over {} writes; live {:.1} MiB, file {:.1} MiB",
        elapsed.as_secs_f64(),
        probe.max_wait.as_secs_f64(),
        probe.writes,
        common::mib(live),
        common::mib(file),
    );
}

/// Live bytes (pages in use) and file bytes (main file plus WAL).
fn sizes(db_path: &Path) -> (u64, u64) {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open reader");
    let pragma = |name: &str| -> u64 {
        conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, i64>(0))
            .expect("pragma") as u64
    };
    let page_size = pragma("page_size");
    let live = (pragma("page_count") - pragma("freelist_count")) * page_size;
    let (main, wal) = common::db_and_wal_bytes(db_path);
    (live, main + wal)
}

/// Statement text, number of bound parameters.
const MAINTENANCE_STATEMENTS: &[(&str, &str, usize)] = &[
    (
        "rollup minute insert",
        "INSERT OR REPLACE INTO rollup_1m (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
         SELECT sm.id, ?1, MIN(sr.value), MAX(sr.value), AVG(sr.value),
            (SELECT sr2.value FROM samples_raw sr2
             WHERE sr2.series_id = sm.id AND sr2.ts_unix_ms >= ?1 AND sr2.ts_unix_ms < ?2
             ORDER BY sr2.ts_unix_ms DESC LIMIT 1)
         FROM series_metadata sm CROSS JOIN samples_raw sr ON sr.series_id = sm.id
         WHERE sr.ts_unix_ms >= ?1 AND sr.ts_unix_ms < ?2
         GROUP BY sm.id",
        2,
    ),
    (
        "rollup hour insert",
        "INSERT OR REPLACE INTO rollup_1h (series_id, bucket_start_unix_ms, min_value, max_value, avg_value, last_value)
         SELECT sm.id, ?1, MIN(r.min_value), MAX(r.max_value), AVG(r.avg_value),
            (SELECT r2.last_value FROM rollup_1m r2
             WHERE r2.series_id = sm.id AND r2.bucket_start_unix_ms >= ?1 AND r2.bucket_start_unix_ms < ?2
             ORDER BY r2.bucket_start_unix_ms DESC LIMIT 1)
         FROM series_metadata sm CROSS JOIN rollup_1m r ON r.series_id = sm.id
         WHERE r.bucket_start_unix_ms >= ?1 AND r.bucket_start_unix_ms < ?2
         GROUP BY sm.id",
        2,
    ),
    (
        "rollup catch-up first raw",
        "SELECT MIN((SELECT sr.ts_unix_ms FROM samples_raw sr
         WHERE sr.series_id = sm.id AND sr.ts_unix_ms >= ?1 AND sr.ts_unix_ms < ?2
         ORDER BY sr.ts_unix_ms LIMIT 1))
         FROM series_metadata sm",
        2,
    ),
    (
        "rollup catch-up first rollup_1m",
        "SELECT MIN((SELECT r.bucket_start_unix_ms FROM rollup_1m r
         WHERE r.series_id = sm.id AND r.bucket_start_unix_ms >= ?1 AND r.bucket_start_unix_ms < ?2
         ORDER BY r.bucket_start_unix_ms LIMIT 1))
         FROM series_metadata sm",
        2,
    ),
    (
        "rollup catch-up last rollup_1m",
        "SELECT MAX((SELECT r.bucket_start_unix_ms FROM rollup_1m r
         WHERE r.series_id = sm.id ORDER BY r.bucket_start_unix_ms DESC LIMIT 1))
         FROM series_metadata sm",
        0,
    ),
    (
        "usage minute roll select",
        "SELECT metric, bucket_start_unix_ms, app_id, avg_value, max_value FROM process_usage_10s
         WHERE metric IN (0, 1, 2) AND bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2",
        2,
    ),
    (
        "usage hour roll select",
        "SELECT metric, bucket_start_unix_ms, app_id, avg_value, max_value FROM process_usage_1m
         WHERE metric IN (0, 1, 2) AND bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2",
        2,
    ),
    (
        "usage catch-up first 10s",
        "SELECT bucket_start_unix_ms FROM process_usage_10s
         WHERE metric = ?3 AND bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2
         ORDER BY bucket_start_unix_ms LIMIT 1",
        3,
    ),
    (
        "usage minute delete",
        "DELETE FROM process_usage_1m WHERE metric IN (0, 1, 2) AND bucket_start_unix_ms = ?1",
        1,
    ),
    (
        "usage hour delete",
        "DELETE FROM process_usage_1h WHERE metric IN (0, 1, 2) AND bucket_start_unix_ms = ?1",
        1,
    ),
    (
        "retention and size cap next series_id samples_raw",
        "SELECT MIN(series_id) FROM samples_raw WHERE series_id >= ?1",
        1,
    ),
    (
        "retention chunk boundary samples_raw",
        "SELECT ts_unix_ms FROM samples_raw WHERE series_id = ?1 AND ts_unix_ms < ?2 ORDER BY ts_unix_ms LIMIT 1 OFFSET ?3",
        3,
    ),
    (
        "retention and size cap delete samples_raw",
        "DELETE FROM samples_raw WHERE series_id = ?1 AND ts_unix_ms < ?2",
        2,
    ),
    ("size cap oldest samples_raw", "SELECT MIN(ts_unix_ms) FROM samples_raw WHERE series_id = ?1", 1),
    (
        "retention and size cap next series_id rollup_1m",
        "SELECT MIN(series_id) FROM rollup_1m WHERE series_id >= ?1",
        1,
    ),
    (
        "retention chunk boundary rollup_1m",
        "SELECT bucket_start_unix_ms FROM rollup_1m WHERE series_id = ?1 AND bucket_start_unix_ms < ?2 ORDER BY bucket_start_unix_ms LIMIT 1 OFFSET ?3",
        3,
    ),
    (
        "retention and size cap delete rollup_1m",
        "DELETE FROM rollup_1m WHERE series_id = ?1 AND bucket_start_unix_ms < ?2",
        2,
    ),
    ("size cap oldest rollup_1m", "SELECT MIN(bucket_start_unix_ms) FROM rollup_1m WHERE series_id = ?1", 1),
    (
        "retention and size cap next series_id rollup_1h",
        "SELECT MIN(series_id) FROM rollup_1h WHERE series_id >= ?1",
        1,
    ),
    (
        "retention chunk boundary rollup_1h",
        "SELECT bucket_start_unix_ms FROM rollup_1h WHERE series_id = ?1 AND bucket_start_unix_ms < ?2 ORDER BY bucket_start_unix_ms LIMIT 1 OFFSET ?3",
        3,
    ),
    (
        "retention and size cap delete rollup_1h",
        "DELETE FROM rollup_1h WHERE series_id = ?1 AND bucket_start_unix_ms < ?2",
        2,
    ),
    ("size cap oldest rollup_1h", "SELECT MIN(bucket_start_unix_ms) FROM rollup_1h WHERE series_id = ?1", 1),
    (
        "retention and size cap next metric process_usage_10s",
        "SELECT MIN(metric) FROM process_usage_10s WHERE metric >= ?1",
        1,
    ),
    (
        "retention chunk boundary process_usage_10s",
        "SELECT bucket_start_unix_ms FROM process_usage_10s WHERE metric = ?1 AND bucket_start_unix_ms < ?2 ORDER BY bucket_start_unix_ms LIMIT 1 OFFSET ?3",
        3,
    ),
    (
        "retention and size cap delete process_usage_10s",
        "DELETE FROM process_usage_10s WHERE metric = ?1 AND bucket_start_unix_ms < ?2",
        2,
    ),
    ("size cap oldest process_usage_10s", "SELECT MIN(bucket_start_unix_ms) FROM process_usage_10s WHERE metric = ?1", 1),
    (
        "orphan series prune",
        "DELETE FROM series_metadata
         WHERE created_at_unix_ms < ?1
           AND NOT EXISTS (SELECT 1 FROM samples_raw WHERE series_id = series_metadata.id)
           AND NOT EXISTS (SELECT 1 FROM rollup_1m WHERE series_id = series_metadata.id)
           AND NOT EXISTS (SELECT 1 FROM rollup_1h WHERE series_id = series_metadata.id)",
        1,
    ),
    (
        "orphan process_apps prune",
        "DELETE FROM process_apps
         WHERE id > 2 AND last_seen_unix_ms < ?1
           AND id NOT IN (
               SELECT app_id FROM process_usage_10s
               UNION SELECT app_id FROM process_usage_1m
               UNION SELECT app_id FROM process_usage_1h)",
        1,
    ),
];

fn print_query_plans(db_path: &Path, seed: &Seed) {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open reader");
    let bindings = [seed.end_ms - HOUR_MS, seed.end_ms, 1000];
    println!("bench_maintenance: EXPLAIN QUERY PLAN per maintenance statement");
    for (label, sql, nparams) in MAINTENANCE_STATEMENTS {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare plan");
        let args = if *nparams == 1 && label.starts_with("size cap") {
            vec![bindings[2]]
        } else {
            bindings[..*nparams].to_vec()
        };
        let details: Vec<String> = stmt
            .query_map(params_from_iter(args), |row| row.get::<_, String>(3))
            .expect("run plan")
            .map(|row| row.expect("plan row"))
            .collect();
        println!("  {label}");
        for detail in details {
            // `sm` is `series_metadata`, one row per series, driving per-series seeks.
            let series_driver = detail == "SCAN sm" || detail.starts_with("SCAN sm ");
            let flag =
                if !series_driver && (detail.starts_with("SCAN") || detail.contains(" SCAN ")) {
                    "   <-- SCAN"
                } else {
                    ""
                };
            println!("    {detail}{flag}");
        }
    }
}

#[test]
#[ignore = "benchmark: run explicitly, see module doc comment"]
fn maintenance_jobs_cost_and_writer_stall() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build runtime");

    runtime.block_on(async move {
        let seed = Seed::from_env();
        let dir = tempfile::tempdir().expect("create tempdir");
        let db_path = dir.path().join("bench.db");
        let config = seed.config(db_path.clone());
        let store = Store::open(config.clone()).await.expect("open store");
        println!(
            "bench_maintenance: seeding {} series, {} h raw, {} d rollup_1m, {} d rollup_1h",
            seed.series, seed.raw_hours, seed.rollup_1m_days, seed.rollup_1h_days
        );

        let seeding = Instant::now();
        seed.write(&store).await;
        store.writer().checkpoint().await.expect("checkpoint");
        let (live, file) = sizes(&db_path);
        println!(
            "bench_maintenance: seeded in {:.1}s; live {:.1} MiB, file {:.1} MiB",
            seeding.elapsed().as_secs_f64(),
            common::mib(live),
            common::mib(file)
        );

        let metrics = store.metrics();
        // Probe samples sit after every seeded span so no job touches them.
        let next_ts_ms = Arc::new(AtomicI64::new(now_ms() + DAY_MS));
        let writer = store.writer();
        let write_before = common::process_write_bytes();

        let (_, elapsed, cpu, probe) = with_probe(&metrics, &next_ts_ms, async {
            tokio::time::sleep(Duration::from_secs(3)).await;
        })
        .await;
        report("idle baseline", elapsed, cpu, &probe, &db_path);

        let rollup = RollupJob::new();
        let raw_start = seed.raw_start_ms();
        let minute_buckets = seed.raw_hours * 60;
        let (_, elapsed, cpu, probe) = with_probe(&metrics, &next_ts_ms, async {
            for i in 0..minute_buckets {
                rollup
                    .compute_minute_bucket(writer, from_ms(raw_start + i * MINUTE_MS))
                    .await
                    .expect("minute rollup");
            }
        })
        .await;
        report(
            &format!("minute rollup x{minute_buckets}"),
            elapsed,
            cpu,
            &probe,
            &db_path,
        );

        let hour_start = seed.rollup_1m_start_ms();
        let hour_buckets = seed.rollup_1m_days * 24;
        let (_, elapsed, cpu, probe) = with_probe(&metrics, &next_ts_ms, async {
            for i in 0..hour_buckets {
                rollup
                    .compute_hour_bucket(writer, from_ms(hour_start + i * HOUR_MS))
                    .await
                    .expect("hour rollup");
            }
        })
        .await;
        report(
            &format!("hour rollup x{hour_buckets}"),
            elapsed,
            cpu,
            &probe,
            &db_path,
        );

        let mut retention = RetentionJob::new(&config);
        retention.max_db_size_bytes = u64::MAX;
        let (stats, elapsed, cpu, probe) = with_probe(&metrics, &next_ts_ms, async {
            retention
                .run_once(writer, &db_path, uplink_core::time::now())
                .await
                .expect("retention pass")
        })
        .await;
        report("retention pass", elapsed, cpu, &probe, &db_path);
        println!(
            "bench_maintenance: retention deleted raw {} rollup_1m {} rollup_1h {}, reclaimed {} pages",
            stats.raw_deleted, stats.rollup_1m_deleted, stats.rollup_1h_deleted, stats.pages_reclaimed
        );
        {
            let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .expect("open reader");
            let pragma = |name: &str| -> i64 {
                conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
                    .expect("pragma")
            };
            println!(
                "bench_maintenance: after retention auto_vacuum={} freelist_pages={}",
                pragma("auto_vacuum"),
                pragma("freelist_count")
            );
        }

        let (_, file) = sizes(&db_path);
        let trim_mib = env_i64("STORE_BENCH_CAP_TRIM_MIB", 1) as u64;
        let cap_timeout = Duration::from_secs(env_i64("STORE_BENCH_CAP_TIMEOUT_S", 90) as u64);
        retention.max_db_size_bytes = file.saturating_sub(trim_mib * 1024 * 1024);
        let mut cap_stats = RetentionStats::default();
        let (finished, elapsed, cpu, probe) = with_probe(&metrics, &next_ts_ms, async {
            tokio::time::timeout(
                cap_timeout,
                retention.enforce_size_cap(writer, &db_path, &mut cap_stats),
            )
            .await
        })
        .await;
        match finished {
            Ok(result) => result.expect("size cap"),
            Err(_) => println!(
                "bench_maintenance: size cap did not reach its {:.1} MiB target within {:.0}s and was stopped",
                common::mib(retention.max_db_size_bytes),
                cap_timeout.as_secs_f64()
            ),
        }
        report("size cap", elapsed, cpu, &probe, &db_path);
        println!(
            "bench_maintenance: size cap trimmed raw {} rollup_1m {} rollup_1h {}, reclaimed {} pages",
            cap_stats.size_cap_samples_raw_trimmed,
            cap_stats.size_cap_rollup_1m_trimmed,
            cap_stats.size_cap_rollup_1h_trimmed,
            cap_stats.pages_reclaimed
        );
        println!(
            "bench_maintenance: wrote {:.1} MiB to storage across all jobs",
            common::mib(common::process_write_bytes().saturating_sub(write_before))
        );

        print_query_plans(&db_path, &seed);
    });
}
