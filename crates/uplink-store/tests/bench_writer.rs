//! Sustained-throughput benchmark for [`uplink_store::StoreWriter`].
//!
//! Ignored by default (`cargo test` skips it); run explicitly with:
//! `cargo test -p uplink-store --test bench_writer -- --ignored --nocapture`
//!
//! ## What this measures, and how
//!
//! The item brief requires demonstrating 2000 series/s sustained for a
//! *simulated* 1-hour window (not a real wall-clock hour), with the writer
//! task's CPU overhead kept under 2%. This drives the writer with 2000
//! distinct series, each contributing one sample per simulated second (the
//! same 1s granularity `samples_raw` is designed for - see
//! `migrations/0001_init.sql`), for 3600 simulated seconds: 7,200,000
//! writes total, timestamped with synthetic (not real-clock) values.
//!
//! Rather than actually pacing the loop to real wall-clock seconds (which
//! would make this benchmark take a real hour), every write is enqueued as
//! fast as the writer can absorb it, and only the *elapsed real wall-clock
//! time* to enqueue + commit all 7,200,000 writes is measured. Because this
//! workload never blocks on a real sleep or idle wait (it is CPU + local
//! disk I/O bound the entire time it runs), wall-clock elapsed time here is
//! a conservative upper bound on actual CPU-busy time - measuring true
//! per-thread CPU time (e.g. via `GetProcessTimes` on Windows or
//! `/proc/self/stat` on Linux) would only ever report a number at or below
//! this wall-clock figure. The reported percentage is:
//!
//! ```text
//! cpu_percent_proxy = (measured_wall_clock_seconds / 3600.0) * 100.0
//! ```
//!
//! i.e. "what fraction of a real hour would the writer actually be busy for,
//! if this same 7.2M-write workload were spread evenly across a real hour
//! at 2000 series/s instead of run back-to-back". Staying under 2% here is
//! therefore a stronger guarantee than the brief's literal ask, not a
//! weaker one.
//!
//! The wall-clock proxy counts I/O wait as cost, so the run also reports the
//! process's real user + kernel CPU time (and that as a percentage of the
//! simulated hour) plus the bytes the process wrote to storage. The budget
//! assertion still uses the proxy, the stricter of the two.
//!
//! ## What is written, and why
//!
//! Two cadences are measured over the same samples. Per tick: each simulated
//! second is one `MetricsRepo::insert_samples` call carrying that second's
//! 2000 samples, awaited to its commit. Per window: the agent's
//! `StoreMetricSink` queues ticks and its flusher writes them every 5 s as
//! one `insert_samples` call, followed by `StoreWriter::passive_checkpoint`;
//! that run does the same. Committing a window at once rewrites each series'
//! leaf page once per window instead of once per tick.
//!
//! ## Where the time goes (measured)
//!
//! Neither the writer's per-write machinery nor fsync latency alone is the
//! cost. Timed separately on the reference machine: the boxed closure,
//! mpsc send and oneshot ack cost ~0.15us per write; re-preparing the insert
//! per row (`execute` vs `prepare_cached`) ~3us; the same inserts against an
//! in-memory database ~1us in total. The rest was disk: with SQLite's default
//! `wal_autocheckpoint` of 1000 pages, every commit of a few hundred rows -
//! each touching its own series' leaf page, since `samples_raw` is clustered
//! by `(series_id, ts)` - pushed the WAL past the threshold, so nearly every
//! commit also ran a checkpoint that copied and synced ~1000 pages. See
//! `schema::WAL_AUTOCHECKPOINT_PAGES` for the setting now used. Most of what
//! remains is reading those 2000 hot leaf pages back through SQLite's default
//! ~2 MB page cache, which holds only ~500 of them. Numbers are in
//! `docs/performance/budget-verification.md`.

mod common;

use std::time::Instant;

use rusqlite::params;
use uplink_core::time::{now, Timestamp};
use uplink_store::repos::metrics::Sample;
use uplink_store::{Store, StoreConfig};

const SERIES_COUNT: i64 = 2000;
const SIMULATED_SECONDS: i64 = 3600;
const CPU_BUDGET_PERCENT: f64 = 2.0;

fn to_unix_ms(ts: Timestamp) -> i64 {
    (ts.unix_timestamp_nanos() / 1_000_000) as i64
}

/// How often the simulated hour's samples are committed.
#[derive(Debug, Clone, Copy)]
struct Cadence {
    /// Simulated seconds of samples per commit.
    seconds_per_commit: i64,
    /// Run a passive WAL checkpoint after each commit.
    checkpoint: bool,
}

impl Cadence {
    const PER_TICK: Self = Self {
        seconds_per_commit: 1,
        checkpoint: false,
    };

    /// The agent's metric sink: a 5 s window and a passive checkpoint.
    const SINK_WINDOW: Self = Self {
        seconds_per_commit: 5,
        checkpoint: true,
    };

    /// Writes the simulated hour at this cadence, prints wall-clock time,
    /// process CPU and bytes written, and asserts the CPU budget.
    fn run(self, label: &str) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");
        runtime.block_on(self.run_async(label));
    }

    async fn run_async(self, label: &str) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let db_path = dir.path().join("bench.db");
        let store = Store::open(StoreConfig::at_path(&db_path))
            .await
            .expect("open store");

        let base = now();
        let base_ms = to_unix_ms(base);
        // Bulk-create all 2000 series in a single transaction rather than
        // 2000 sequential, individually-awaited `upsert_series` calls: each
        // of those would be its own single-item batch, throttled to the
        // production writer's 1s flush interval (see `BatchConfig`), which
        // would make just the setup phase take ~2000 x 1s. This is setup,
        // not part of the measured section anyway.
        store
            .writer()
            .submit(move |tx| {
                for i in 0..SERIES_COUNT {
                    tx.execute(
                        "INSERT INTO series_metadata (pillar, app_identity_id, series_name, series_kind, unit, created_at_unix_ms)
                         VALUES ('bench', NULL, ?1, 'gauge', NULL, ?2)",
                        params![format!("synthetic_{i}"), base_ms],
                    )?;
                }
                Ok(())
            })
            .await
            .expect("bulk create series");

        // `store` opened a brand-new empty database above, and the bulk
        // insert just above ran as a single transaction inserting rows
        // `synthetic_0..synthetic_{SERIES_COUNT-1}` in order, so
        // `AUTOINCREMENT` ids are exactly `1..=SERIES_COUNT` - no need for a
        // read round trip just to learn ids we already know deterministically.
        let series_ids: Vec<i64> = (1..=SERIES_COUNT).collect();

        let total_writes = SERIES_COUNT * SIMULATED_SECONDS;
        let metrics = store.metrics();
        let cpu_before = common::CpuTimes::now();
        let written_before = common::process_write_bytes();
        let started = Instant::now();

        let mut second = 0;
        while second < SIMULATED_SECONDS {
            let window = second..(second + self.seconds_per_commit).min(SIMULATED_SECONDS);
            let samples: Vec<Sample> = window
                .clone()
                .flat_map(|second| {
                    let ts = base + time::Duration::seconds(second);
                    let value = (second % 100) as f64;
                    series_ids.iter().map(move |&series_id| Sample {
                        series_id,
                        ts,
                        value,
                    })
                })
                .collect();
            let write = metrics
                .insert_samples(samples)
                .await
                .expect("the window's batch commits");
            assert!(write.is_complete(), "every bench series exists");
            if self.checkpoint {
                store
                    .writer()
                    .passive_checkpoint()
                    .await
                    .expect("passive checkpoint");
            }
            second = window.end;
        }

        let elapsed = started.elapsed();
        let cpu = common::CpuTimes::now().since(cpu_before);
        let written = common::process_write_bytes().saturating_sub(written_before);
        let (main_bytes, wal_bytes) = common::db_and_wal_bytes(&db_path);
        let cpu_percent_real = (cpu.total().as_secs_f64() / SIMULATED_SECONDS as f64) * 100.0;
        let cpu_percent_proxy = (elapsed.as_secs_f64() / SIMULATED_SECONDS as f64) * 100.0;
        let rows_per_sec = total_writes as f64 / elapsed.as_secs_f64();

        println!(
            "bench_writer [{label}]: {total_writes} writes ({SERIES_COUNT} series x {SIMULATED_SECONDS} simulated seconds, \
             {self:?}) in {elapsed:?} wall-clock ({rows_per_sec:.0} rows/s) => {cpu_percent_proxy:.4}% of a simulated \
             {SIMULATED_SECONDS}s hour (budget: {CPU_BUDGET_PERCENT}%)"
        );

        println!(
            "bench_writer [{label}]: process {cpu} => {cpu_percent_real:.4}% of a simulated {SIMULATED_SECONDS}s hour; \
             wrote {:.1} MiB to storage; db {:.1} MiB + wal {:.1} MiB at the end",
            common::mib(written),
            common::mib(main_bytes),
            common::mib(wal_bytes)
        );

        assert!(
            cpu_percent_proxy < CPU_BUDGET_PERCENT,
            "writer CPU-time proxy {cpu_percent_proxy:.4}% exceeded the {CPU_BUDGET_PERCENT}% budget \
             (elapsed {elapsed:?} for {total_writes} writes)"
        );
    }
}

#[test]
#[ignore = "benchmark: run explicitly, see module doc comment"]
fn writer_sustains_2000_series_per_second_under_two_percent_cpu_budget() {
    Cadence::PER_TICK.run("per tick");
}

#[test]
#[ignore = "benchmark: run explicitly, see module doc comment"]
fn writer_sustains_2000_series_in_5_second_windows_under_two_percent_cpu_budget() {
    Cadence::SINK_WINDOW.run("5 s window");
}
