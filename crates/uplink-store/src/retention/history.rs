//! History retention: finished alerts, install events, reliability records
//! and the action audit log are deleted by age and, except for the audit
//! log, by row count. Rows still in use are never deleted: see the
//! `expendable` condition of each table.

use rusqlite::{params, OptionalExtension, Transaction};
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::timeutil::to_unix_ms;
use crate::writer::{StoreWriter, FLUSH_NOW_ROWS};

/// Rows one write deletes.
const CHUNK_ROWS: i64 = 2_000;

/// Rows one pass deletes per table. A long backlog, as on the first pass
/// after an upgrade, is worked off over several passes.
const PASS_ROWS: i64 = 50_000;

/// Rows of one table the size cap deletes per write.
const SIZE_CAP_CHUNK_ROWS: i64 = 1_000;

/// A table of finished occurrences with an `id` key and an index on `ts`.
#[derive(Debug, Clone, Copy)]
pub(super) struct HistoryTable {
    name: &'static str,
    ts: &'static str,
    /// When the row's subject ended, never before `ts`; a row's age counts
    /// from here.
    ended: &'static str,
    /// Which rows may go at all. `?1` is the current time in Unix
    /// milliseconds.
    expendable: &'static str,
}

/// Open alerts stay, and so does an alert that carries a running snooze even
/// after it cleared: the snooze is read back from it at start. A one-off
/// alert never records an end, acknowledged or not, so it is never open.
pub(super) const ALERTS: HistoryTable = HistoryTable {
    name: "alerts",
    ts: "fired_at_unix_ms",
    ended: "MAX(fired_at_unix_ms, IFNULL(resolved_at_unix_ms, fired_at_unix_ms))",
    expendable: "(resolved_at_unix_ms IS NOT NULL OR pairs_with_resolve = 0)
        AND IFNULL(snoozed_until_unix_ms, 0) <= ?1",
};

/// The inventory reads a package's last change from its newest row and when
/// it was first noticed from its newest detected install, so both stay.
pub(super) const INSTALLS: HistoryTable = HistoryTable {
    name: "installs_events",
    ts: "ts_unix_ms",
    ended: "ts_unix_ms",
    expendable:
        "EXISTS (
            SELECT 1 FROM installs_events AS newer
            WHERE newer.package_key = installs_events.package_key
              AND (newer.ts_unix_ms, newer.id) > (installs_events.ts_unix_ms, installs_events.id))
        AND (change_kind <> 'installed' OR precision <> 'detected' OR EXISTS (
            SELECT 1 FROM installs_events AS newer
            WHERE newer.package_key = installs_events.package_key
              AND newer.change_kind = 'installed' AND newer.precision = 'detected'
              AND (newer.ts_unix_ms, newer.id) > (installs_events.ts_unix_ms, installs_events.id)))",
};

pub(super) const RELIABILITY: HistoryTable = HistoryTable {
    name: "reliability_events",
    ts: "ts_unix_ms",
    ended: "ts_unix_ms",
    expendable: "TRUE",
};

const ACTIONS: HistoryTable = HistoryTable {
    name: "actions_log",
    ts: "fired_at_unix_ms",
    ended: "fired_at_unix_ms",
    expendable: "TRUE",
};

impl HistoryTable {
    /// Deletes the oldest expendable rows that `condition` selects.
    fn delete_sql(&self, condition: &str, limit: &str) -> String {
        let Self {
            name,
            ts,
            expendable,
            ..
        } = self;
        format!(
            "DELETE FROM {name} WHERE id IN (
                 SELECT id FROM {name} WHERE {condition} AND ({expendable})
                 ORDER BY {ts}, id LIMIT {limit})"
        )
    }

    fn aged_sql(&self) -> String {
        let condition = format!("{} < ?2 AND {} < ?2", self.ts, self.ended);
        self.delete_sql(&condition, "?3")
    }

    fn surplus_sql(&self) -> String {
        self.delete_sql(&format!("({}, id) <= (?2, ?3)", self.ts), "?4")
    }

    /// Time and id of the newest row beyond the newest `?1`.
    fn surplus_start_sql(&self) -> String {
        format!(
            "SELECT {ts}, id FROM {} ORDER BY {ts} DESC, id DESC LIMIT 1 OFFSET ?1",
            self.name,
            ts = self.ts
        )
    }

    fn oldest_sql(&self) -> String {
        self.delete_sql("TRUE", "?2")
    }

    /// Deletes the oldest expendable rows for the size cap. Returns the rows
    /// deleted, `None` once only rows that must stay are left.
    pub(super) fn trim_oldest(
        &self,
        tx: &Transaction<'_>,
        now_ms: i64,
    ) -> rusqlite::Result<Option<usize>> {
        let rows = tx
            .prepare_cached(&self.oldest_sql())?
            .execute(params![now_ms, SIZE_CAP_CHUNK_ROWS])?;
        Ok((rows > 0).then_some(rows))
    }
}

/// Retention of the history tables. Alerts, install events and reliability
/// records older than `max_age` go first, then the oldest beyond the newest
/// `max_rows` of each table. The action audit log only ages out, after
/// `audit_max_age` or `max_age`, whichever is longer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRetention {
    pub max_age: time::Duration,
    pub audit_max_age: time::Duration,
    pub max_rows: u64,
    chunk_rows: i64,
    pass_rows: i64,
}

impl Default for HistoryRetention {
    fn default() -> Self {
        Self {
            max_age: time::Duration::days(90),
            audit_max_age: time::Duration::days(365),
            max_rows: 50_000,
            chunk_rows: CHUNK_ROWS,
            pass_rows: PASS_ROWS,
        }
    }
}

/// Rows deleted by one [`HistoryRetention::run_once`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPruneStats {
    pub alerts: u64,
    pub installs: u64,
    pub reliability: u64,
    pub actions: u64,
}

impl HistoryRetention {
    /// The default limits with another age for alerts, install events and
    /// reliability records.
    pub fn with_max_age(max_age: time::Duration) -> Self {
        Self {
            max_age,
            ..Self::default()
        }
    }

    /// Prunes once against `now` (a parameter so tests can use synthetic
    /// time), deleting a bounded number of rows; what is left waits for the
    /// next pass.
    pub async fn run_once(
        &self,
        writer: &StoreWriter,
        now: Timestamp,
    ) -> Result<HistoryPruneStats, StoreError> {
        let rows = Some(self.max_rows);
        let audit_age = self.audit_max_age.max(self.max_age);
        Ok(HistoryPruneStats {
            alerts: self.prune(writer, ALERTS, now, self.max_age, rows).await?,
            installs: self
                .prune(writer, INSTALLS, now, self.max_age, rows)
                .await?,
            reliability: self
                .prune(writer, RELIABILITY, now, self.max_age, rows)
                .await?,
            actions: self.prune(writer, ACTIONS, now, audit_age, None).await?,
        })
    }

    async fn prune(
        &self,
        writer: &StoreWriter,
        table: HistoryTable,
        now: Timestamp,
        max_age: time::Duration,
        max_rows: Option<u64>,
    ) -> Result<u64, StoreError> {
        let now_ms = to_unix_ms(now);
        let before_ms = to_unix_ms(now.saturating_sub(max_age));
        let mut budget = self.pass_rows;
        let aged = self
            .delete_chunks(writer, &mut budget, move |tx, limit| {
                tx.prepare_cached(&table.aged_sql())?
                    .execute(params![now_ms, before_ms, limit])
            })
            .await?;
        let Some(max_rows) = max_rows else {
            return Ok(aged);
        };
        let keep = i64::try_from(max_rows).unwrap_or(i64::MAX);
        let surplus: Option<(i64, i64)> = writer
            .submit_rows_returning(FLUSH_NOW_ROWS, move |tx| {
                tx.prepare_cached(&table.surplus_start_sql())?
                    .query_row(params![keep], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()
            })
            .await?;
        let Some((ts_ms, id)) = surplus else {
            return Ok(aged);
        };
        let surplus = self
            .delete_chunks(writer, &mut budget, move |tx, limit| {
                tx.prepare_cached(&table.surplus_sql())?
                    .execute(params![now_ms, ts_ms, id, limit])
            })
            .await?;
        Ok(aged + surplus)
    }

    /// Runs `delete` with its row limit, one committed write at a time, until
    /// it finds fewer rows than allowed or `budget` is used up.
    async fn delete_chunks(
        &self,
        writer: &StoreWriter,
        budget: &mut i64,
        delete: impl Fn(&Transaction<'_>, i64) -> rusqlite::Result<usize> + Copy + Send + 'static,
    ) -> Result<u64, StoreError> {
        let mut total = 0;
        while *budget > 0 {
            let limit = self.chunk_rows.min(*budget);
            let deleted = writer
                .submit_rows_returning(FLUSH_NOW_ROWS, move |tx| delete(tx, limit))
                .await? as i64;
            total += deleted as u64;
            *budget -= deleted;
            if deleted < limit {
                break;
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::test_support::open_test_store;
    use crate::Store;

    const DAY_MS: i64 = 24 * 3_600_000;

    /// A store with rows placed a number of days before `now`.
    struct Fixture {
        store: Store,
        now: Timestamp,
        now_ms: i64,
    }

    /// An `alerts` row; days count back from now, a negative one lies ahead.
    #[derive(Clone, Copy)]
    struct AlertRow {
        fired: i64,
        resolved: Option<i64>,
        paired: bool,
        snoozed_until: Option<i64>,
        acknowledged: bool,
    }

    impl AlertRow {
        fn paired(fired: i64, resolved: Option<i64>) -> Self {
            Self {
                fired,
                resolved,
                paired: true,
                snoozed_until: None,
                acknowledged: false,
            }
        }

        fn one_off(fired: i64) -> Self {
            Self {
                paired: false,
                ..Self::paired(fired, None)
            }
        }
    }

    impl Fixture {
        async fn new() -> Self {
            let now = uplink_core::time::now();
            Self {
                store: open_test_store().await,
                now,
                now_ms: to_unix_ms(now),
            }
        }

        fn ago(&self, days: i64) -> i64 {
            self.now_ms - days * DAY_MS
        }

        async fn insert(&self, sql: &'static str, rows: Vec<Vec<rusqlite::types::Value>>) {
            self.store
                .writer()
                .submit(move |tx| {
                    let mut insert = tx.prepare(sql)?;
                    for row in rows {
                        insert.execute(rusqlite::params_from_iter(row))?;
                    }
                    Ok(())
                })
                .await
                .expect("seed rows");
        }

        async fn alerts(&self, rows: &[AlertRow]) {
            let rows = rows
                .iter()
                .map(|row| {
                    vec![
                        self.ago(row.fired).into(),
                        row.resolved.map(|days| self.ago(days)).into(),
                        row.paired.into(),
                        row.snoozed_until.map(|days| self.ago(days)).into(),
                        row.acknowledged.then_some(self.ago(row.fired)).into(),
                    ]
                })
                .collect();
            self.insert(
                "INSERT INTO alerts (rule_id, severity, fired_at_unix_ms, resolved_at_unix_ms,
                     pairs_with_resolve, snoozed_until_unix_ms, acknowledged_at_unix_ms)
                 VALUES ('r', 'warning', ?1, ?2, ?3, ?4, ?5)",
                rows,
            )
            .await;
        }

        async fn installs(&self, rows: &[(&str, &str, &str, i64)]) {
            let rows = rows
                .iter()
                .map(|(key, change, precision, days)| {
                    vec![
                        self.ago(*days).into(),
                        change.to_string().into(),
                        precision.to_string().into(),
                        key.to_string().into(),
                    ]
                })
                .collect();
            self.insert(
                "INSERT INTO installs_events
                     (ts_unix_ms, change_kind, precision, detected_by, source, package_key, name)
                 VALUES (?1, ?2, ?3, 'msi', 'msi', ?4, ?4)",
                rows,
            )
            .await;
        }

        async fn reliability(&self, days: impl IntoIterator<Item = i64>) {
            let rows = days
                .into_iter()
                .enumerate()
                .map(|(n, days)| vec![self.ago(days).into(), (n as i64).into()])
                .collect();
            self.insert(
                "INSERT INTO reliability_events
                     (ts_unix_ms, kind, provider, source_record_id, app_name, details_json)
                 VALUES (?1, 'crash', 'p', ?2, 'app', '{}')",
                rows,
            )
            .await;
        }

        async fn actions(&self, days: &[i64]) {
            let rows = days
                .iter()
                .map(|days| vec![self.ago(*days).into()])
                .collect();
            self.insert(
                "INSERT INTO actions_log (action_kind, fired_at_unix_ms) VALUES ('notify', ?1)",
                rows,
            )
            .await;
        }

        async fn run(&self, retention: HistoryRetention) -> HistoryPruneStats {
            retention
                .run_once(self.store.writer(), self.now)
                .await
                .expect("prune")
        }

        /// Ids left in `table`, in the order they were inserted.
        fn left(&self, table: &str) -> Vec<i64> {
            let conn = self.store.reader_for_test();
            let mut stmt = conn
                .prepare(&format!("SELECT id FROM {table} ORDER BY id"))
                .expect("prepare");
            let ids = stmt.query_map([], |row| row.get(0)).expect("query");
            ids.collect::<rusqlite::Result<_>>().expect("ids")
        }
    }

    fn limits(max_age_days: i64, max_rows: u64) -> HistoryRetention {
        HistoryRetention {
            max_rows,
            ..HistoryRetention::with_max_age(time::Duration::days(max_age_days))
        }
    }

    #[tokio::test]
    async fn old_alerts_go_but_open_and_snoozed_ones_stay() {
        let fixture = Fixture::new().await;
        fixture
            .alerts(&[
                AlertRow::paired(200, None),
                AlertRow::paired(200, Some(100)),
                AlertRow::paired(200, Some(1)),
                AlertRow {
                    snoozed_until: Some(-1),
                    ..AlertRow::paired(200, Some(199))
                },
                AlertRow {
                    snoozed_until: Some(150),
                    ..AlertRow::paired(200, Some(199))
                },
                AlertRow {
                    acknowledged: true,
                    ..AlertRow::paired(200, None)
                },
                AlertRow::paired(10, Some(9)),
            ])
            .await;
        let stats = fixture.run(limits(90, 1_000)).await;
        assert_eq!(stats.alerts, 2);
        assert_eq!(fixture.left("alerts"), [1, 3, 4, 6, 7]);
    }

    #[tokio::test]
    async fn one_off_alerts_age_out_whether_acknowledged_or_not() {
        let fixture = Fixture::new().await;
        fixture
            .alerts(&[
                AlertRow::one_off(200),
                AlertRow {
                    acknowledged: true,
                    ..AlertRow::one_off(200)
                },
                AlertRow {
                    snoozed_until: Some(-1),
                    ..AlertRow::one_off(200)
                },
                AlertRow {
                    acknowledged: true,
                    ..AlertRow::one_off(10)
                },
            ])
            .await;
        fixture.run(limits(90, 1_000)).await;
        assert_eq!(fixture.left("alerts"), [3, 4]);
    }

    #[tokio::test]
    async fn the_row_limit_removes_the_oldest_rows_but_never_an_open_alert() {
        let fixture = Fixture::new().await;
        let mut rows = vec![AlertRow::paired(60, None), AlertRow::paired(50, Some(49))];
        rows.extend((1..=5).rev().map(|days| AlertRow::paired(days, Some(0))));
        fixture.alerts(&rows).await;
        fixture.reliability((0..10).rev()).await;
        let stats = fixture.run(limits(90, 3)).await;
        assert_eq!(fixture.left("alerts"), [1, 5, 6, 7]);
        assert_eq!(fixture.left("reliability_events"), [8, 9, 10]);
        assert_eq!((stats.alerts, stats.reliability), (3, 7));
        assert_eq!(fixture.run(limits(90, 3)).await, Default::default());
    }

    #[tokio::test]
    async fn the_inventory_keeps_its_dates_after_a_prune() {
        let fixture = Fixture::new().await;
        fixture
            .installs(&[
                ("quiet", "installed", "exact", 400),
                ("busy", "installed", "detected", 400),
                ("busy", "installed", "detected", 300),
                ("busy", "updated", "exact", 250),
                ("busy", "updated", "exact", 200),
                ("busy", "updated", "exact", 200),
                ("new", "installed", "exact", 300),
                ("new", "updated", "exact", 5),
            ])
            .await;
        fixture
            .insert(
                "INSERT INTO install_inventory
                     (scan_source, ordinal, package_key, name, source, package_json)
                 VALUES ('msi', ?1, ?2, ?2, 'msi', '{}')",
                ["quiet", "busy", "new"]
                    .into_iter()
                    .enumerate()
                    .map(|(n, key)| vec![(n as i64).into(), key.to_string().into()])
                    .collect(),
            )
            .await;
        let dates = || -> Vec<(Option<i64>, Option<i64>)> {
            let conn = fixture.store.reader_for_test();
            let mut stmt = conn
                .prepare(
                    "SELECT (SELECT MAX(ts_unix_ms) FROM installs_events e
                              WHERE e.package_key = i.package_key),
                            (SELECT MAX(ts_unix_ms) FROM installs_events e
                              WHERE e.package_key = i.package_key
                                AND e.change_kind = 'installed' AND e.precision = 'detected')
                     FROM install_inventory i ORDER BY ordinal",
                )
                .expect("prepare");
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("query");
            rows.collect::<rusqlite::Result<_>>().expect("dates")
        };
        let before = dates();
        for max_rows in [1_000, 0] {
            fixture.run(limits(90, max_rows)).await;
            assert_eq!(dates(), before);
        }
        assert_eq!(fixture.left("installs_events"), [1, 3, 6, 8]);
    }

    #[tokio::test]
    async fn the_action_audit_stays_a_year_whatever_the_other_limits_are() {
        let fixture = Fixture::new().await;
        fixture.actions(&[400, 366, 364, 100, 1]).await;
        let stats = fixture.run(limits(7, 1)).await;
        assert_eq!(stats.actions, 2);
        assert_eq!(fixture.left("actions_log"), [3, 4, 5]);
    }

    #[tokio::test]
    async fn one_pass_is_bounded_and_the_next_carries_on() {
        let fixture = Fixture::new().await;
        fixture.reliability(std::iter::repeat_n(200, 25)).await;
        let retention = HistoryRetention {
            chunk_rows: 4,
            pass_rows: 10,
            ..limits(90, 1_000)
        };
        for deleted in [10, 10, 5, 0] {
            assert_eq!(fixture.run(retention).await.reliability, deleted);
        }
    }

    #[tokio::test]
    async fn the_size_cap_may_take_finished_history_but_not_what_is_in_use() {
        let fixture = Fixture::new().await;
        fixture
            .alerts(&[
                AlertRow::paired(3, None),
                AlertRow::paired(3, Some(2)),
                AlertRow {
                    snoozed_until: Some(-1),
                    ..AlertRow::paired(3, Some(2))
                },
            ])
            .await;
        fixture
            .installs(&[("a", "installed", "exact", 3), ("a", "updated", "exact", 2)])
            .await;
        fixture.reliability([1]).await;
        fixture.actions(&[1]).await;
        let mut job = crate::retention::RetentionJob::new(fixture.store.config());
        job.max_db_size_bytes = 1;
        let stats = job
            .run_once(fixture.store.writer(), Path::new("unused"), fixture.now)
            .await
            .expect("size cap");
        assert_eq!(stats.size_cap_history_trimmed, 3);
        assert_eq!(fixture.left("alerts"), [1, 3]);
        assert_eq!(fixture.left("installs_events"), [2]);
        assert_eq!(fixture.left("reliability_events"), [0; 0]);
        assert_eq!(fixture.left("actions_log"), [1], "the audit log stays");
    }

    #[test]
    fn every_statement_walks_the_time_index() {
        let conn = crate::schema::open_writer_connection(Path::new(":memory:")).expect("migrate");
        for table in [ALERTS, INSTALLS, RELIABILITY, ACTIONS] {
            for sql in [
                table.aged_sql(),
                table.surplus_sql(),
                table.surplus_start_sql(),
                table.oldest_sql(),
            ] {
                let mut plan = conn
                    .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                    .expect("prepare plan");
                let nulls = vec![rusqlite::types::Null; plan.parameter_count()];
                let details: Vec<String> = plan
                    .query_map(rusqlite::params_from_iter(nulls), |row| row.get(3))
                    .expect("plan")
                    .collect::<rusqlite::Result<_>>()
                    .expect("plan rows");
                assert!(
                    !details
                        .iter()
                        .any(|d| d.contains("TEMP B-TREE") || d == &format!("SCAN {}", table.name)),
                    "{sql}: {details:?}"
                );
            }
        }
    }
}
