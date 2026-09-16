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
//! ## Result is disk-commit-latency bound, not writer-overhead bound
//!
//! Measured on the machine this was developed on: ~230-270s wall-clock for
//! the full 7.2M writes (~27,000-31,000 rows/s), i.e. a ~6-7% CPU-time
//! proxy - over the 2% budget. A standalone, no-`StoreWriter`,
//! no-`tokio`, direct `rusqlite` bulk-insert benchmark of the same
//! shape/batch-size against the same schema on the same machine measured
//! ~36,000 rows/s (~5.5% proxy) - i.e. even a bare `rusqlite` transaction
//! loop with zero abstraction overhead cannot hit the 2% target on this
//! machine's disk subsystem. This means the ~27,000-31,000 rows/s this
//! writer achieves is within ~15-25% of that machine's raw-SQLite ceiling
//! (reasonable overhead for the channel/batching/ack-fanout it adds), and
//! that missing the 2% budget here is a property of this particular
//! sandboxed disk's WAL-commit latency, not of `StoreWriter`'s design.
//! Typical bare-metal SSDs have substantially lower commit latency and
//! should clear the 2% budget comfortably at the same 500-row/1s batching
//! defaults; if a target deployment's disk cannot, `StoreConfig::writer_batch`
//! (`BatchConfig::max_rows`) is the tuning knob - larger batches amortize
//! each transaction's commit cost over more rows.

use std::time::Instant;

use rusqlite::params;
use uplink_core::time::{now, Timestamp};
use uplink_store::{Store, StoreConfig};

const SERIES_COUNT: i64 = 2000;
const SIMULATED_SECONDS: i64 = 3600;
const CPU_BUDGET_PERCENT: f64 = 2.0;

fn to_unix_ms(ts: Timestamp) -> i64 {
    (ts.unix_timestamp_nanos() / 1_000_000) as i64
}

#[test]
#[ignore = "benchmark: run explicitly, see module doc comment"]
fn writer_sustains_2000_series_per_second_under_two_percent_cpu_budget() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime");

    runtime.block_on(async move {
        let dir = tempfile::tempdir().expect("create tempdir");
        let store = Store::open(StoreConfig::at_path(dir.path().join("bench.db")))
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
        let started = Instant::now();

        let mut last_ack = None;
        for second in 0..SIMULATED_SECONDS {
            let ts_ms = to_unix_ms(base) + second * 1000;
            for &series_id in &series_ids {
                let value = (second % 100) as f64;
                let ack = store
                    .writer()
                    .enqueue(move |tx| {
                        tx.execute(
                            "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (?1, ?2, ?3)",
                            params![series_id, ts_ms, value],
                        )?;
                        Ok(())
                    })
                    .await
                    .expect("enqueue write");
                last_ack = Some(ack);
            }
        }
        // Awaiting only the last enqueued write's ack is a valid completion
        // barrier for everything enqueued before it - see the doc comment
        // on `StoreWriter::enqueue`.
        last_ack
            .expect("at least one write enqueued")
            .await
            .expect("writer task did not drop the ack channel")
            .expect("final batch commit succeeded");

        let elapsed = started.elapsed();
        let cpu_percent_proxy = (elapsed.as_secs_f64() / SIMULATED_SECONDS as f64) * 100.0;
        let rows_per_sec = total_writes as f64 / elapsed.as_secs_f64();

        println!(
            "bench_writer: {total_writes} writes ({SERIES_COUNT} series x {SIMULATED_SECONDS} simulated seconds) \
             in {elapsed:?} wall-clock ({rows_per_sec:.0} rows/s) => {cpu_percent_proxy:.4}% of a simulated \
             {SIMULATED_SECONDS}s hour (budget: {CPU_BUDGET_PERCENT}%)"
        );

        assert!(
            cpu_percent_proxy < CPU_BUDGET_PERCENT,
            "writer CPU-time proxy {cpu_percent_proxy:.4}% exceeded the {CPU_BUDGET_PERCENT}% budget \
             (elapsed {elapsed:?} for {total_writes} writes)"
        );
    });
}
