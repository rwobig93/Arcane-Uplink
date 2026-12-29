//! `alerts` / `actions_log` repository. This crate only stores alert
//! lifecycle rows and action-audit rows - rule evaluation (deciding when an
//! alert should fire) is out of scope here.

use rusqlite::{params, params_from_iter, OptionalExtension, Transaction};
use uplink_core::action::ActionOutcome;
use uplink_core::time::Timestamp;

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::query::{RowQuery, TimeRange};
use crate::timeutil::{from_unix_ms, to_unix_ms};
use crate::writer::{StoreWriter, FLUSH_NOW_ROWS};

#[derive(Debug, Clone, PartialEq)]
pub struct NewAlert {
    pub rule_id: String,
    pub fired_at: Timestamp,
    pub severity: String,
    pub context_json: Option<String>,
    /// Whether the condition reports its own end; `false` for a one-off.
    pub pairs_with_resolve: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub id: i64,
    pub rule_id: String,
    pub fired_at: Timestamp,
    pub resolved_at: Option<Timestamp>,
    pub severity: String,
    pub context_json: Option<String>,
    pub acknowledged_at_unix_ms: Option<i64>,
    pub acknowledged_by: Option<String>,
    pub snoozed_until_unix_ms: Option<i64>,
    /// The alert's end is recorded but not notified.
    pub clear_quietly: bool,
}

const ALERT_COLUMNS: &str =
    "id, rule_id, fired_at_unix_ms, resolved_at_unix_ms, severity, context_json,
     acknowledged_at_unix_ms, acknowledged_by, snoozed_until_unix_ms, clear_quietly";

/// Which alerts a paged or bulk query covers.
#[derive(Debug, Clone, Copy)]
pub struct AlertSelection {
    pub range: TimeRange,
    /// `Some(true)` resolved only, `Some(false)` firing only.
    pub resolved: Option<bool>,
    pub unacknowledged_only: bool,
}

/// One page of alerts with the counts that frame it.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertPageRows {
    pub alerts: Vec<Alert>,
    /// Rows in the selection.
    pub total: u32,
    /// Rows in the selection ignoring `unacknowledged_only`.
    pub unfiltered_total: u32,
}

const SELECTION_WHERE: &str = "fired_at_unix_ms >= ?1 AND fired_at_unix_ms < ?2
     AND (?3 IS NULL OR (resolved_at_unix_ms IS NOT NULL) = ?3)
     AND (?4 = 0 OR acknowledged_at_unix_ms IS NULL)";

/// Ids bound per `IN` list, well under SQLite's bound-variable limit.
const ID_CHUNK: usize = 500;

/// An `actions_log` row including the alert rule and outcome columns. Only
/// notify-style actions (alert notifications) write here today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionLogRecord {
    pub rule_id: Option<String>,
    pub app_identity_id: Option<String>,
    pub action_kind: String,
    pub fired_at_unix_ms: i64,
    pub outcome: ActionOutcome,
    pub context_json: Option<String>,
}

/// A stored [`ActionLogRecord`] with its row id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionLogRow {
    pub id: i64,
    pub record: ActionLogRecord,
}

#[derive(Clone)]
pub struct AlertsRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

/// Every write commits as soon as it is queued: the alert engine and the
/// notifier wait for each one before taking the next input.
impl AlertsRepo {
    pub async fn fire(&self, alert: NewAlert) -> Result<i64, StoreError> {
        let fired_at_ms = to_unix_ms(alert.fired_at);
        self.writer
            .submit_rows_returning(FLUSH_NOW_ROWS, move |tx| {
                tx.execute(
                    "INSERT INTO alerts
                        (rule_id, fired_at_unix_ms, severity, context_json, pairs_with_resolve)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        alert.rule_id,
                        fired_at_ms,
                        alert.severity,
                        alert.context_json,
                        alert.pairs_with_resolve
                    ],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
    }

    pub async fn resolve(&self, alert_id: i64, resolved_at: Timestamp) -> Result<(), StoreError> {
        self.resolve_many(vec![alert_id], resolved_at).await
    }

    /// Marks every alert of `alert_ids` resolved, in one transaction.
    pub async fn resolve_many(
        &self,
        alert_ids: Vec<i64>,
        resolved_at: Timestamp,
    ) -> Result<(), StoreError> {
        let resolved_at_ms = to_unix_ms(resolved_at);
        self.writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| {
                let mut stmt =
                    tx.prepare_cached("UPDATE alerts SET resolved_at_unix_ms = ?1 WHERE id = ?2")?;
                for alert_id in alert_ids {
                    stmt.execute(params![resolved_at_ms, alert_id])?;
                }
                Ok(())
            })
            .await
    }

    pub fn get(&self, alert_id: i64) -> Result<Option<Alert>, StoreError> {
        let conn = self.pool.get()?;
        conn.query_row(
            &format!("SELECT {ALERT_COLUMNS} FROM alerts WHERE id = ?1"),
            params![alert_id],
            Self::alert_from_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// The alerts of `alert_ids` that exist, by ascending id.
    pub fn get_many(&self, alert_ids: &[i64]) -> Result<Vec<Alert>, StoreError> {
        let conn = self.pool.get()?;
        let mut alerts = Vec::with_capacity(alert_ids.len());
        for chunk in alert_ids.chunks(ID_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let mut stmt = conn.prepare(&format!(
                "SELECT {ALERT_COLUMNS} FROM alerts WHERE id IN ({placeholders})"
            ))?;
            let rows = stmt.query_map(params_from_iter(chunk), Self::alert_from_row)?;
            for row in rows {
                alerts.push(row?);
            }
        }
        alerts.sort_by_key(|alert| alert.id);
        alerts.dedup_by_key(|alert| alert.id);
        Ok(alerts)
    }

    /// Acknowledges every alert of `alert_ids` and appends `audits`, in one transaction.
    pub async fn acknowledge_many(
        &self,
        alert_ids: Vec<i64>,
        at_unix_ms: i64,
        by: Option<String>,
        audits: Vec<ActionLogRecord>,
    ) -> Result<(), StoreError> {
        self.writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| {
                let mut stmt = tx.prepare_cached(
                    "UPDATE alerts SET acknowledged_at_unix_ms = ?1, acknowledged_by = ?2 WHERE id = ?3",
                )?;
                for alert_id in alert_ids {
                    stmt.execute(params![at_unix_ms, by, alert_id])?;
                }
                Self::insert_actions(tx, &audits)
            })
            .await
    }

    /// Sets or clears the snooze deadline of every alert of `alert_ids` and appends `audits`, in
    /// one transaction.
    pub async fn set_snooze_many(
        &self,
        alert_ids: Vec<i64>,
        until_unix_ms: Option<i64>,
        audits: Vec<ActionLogRecord>,
    ) -> Result<(), StoreError> {
        self.writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| {
                let mut stmt = tx
                    .prepare_cached("UPDATE alerts SET snoozed_until_unix_ms = ?1 WHERE id = ?2")?;
                for alert_id in alert_ids {
                    stmt.execute(params![until_unix_ms, alert_id])?;
                }
                Self::insert_actions(tx, &audits)
            })
            .await
    }

    /// Marks an alert acknowledged; `by` identifies the acknowledging peer.
    pub async fn acknowledge(
        &self,
        alert_id: i64,
        at_unix_ms: i64,
        by: Option<String>,
    ) -> Result<(), StoreError> {
        self.writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| {
                tx.execute(
                    "UPDATE alerts SET acknowledged_at_unix_ms = ?1, acknowledged_by = ?2 WHERE id = ?3",
                    params![at_unix_ms, by, alert_id],
                )?;
                Ok(())
            })
            .await
    }

    /// Sets (`Some`) or clears (`None`) an alert's snooze deadline.
    pub async fn set_snooze(
        &self,
        alert_id: i64,
        until_unix_ms: Option<i64>,
    ) -> Result<(), StoreError> {
        self.writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| {
                tx.execute(
                    "UPDATE alerts SET snoozed_until_unix_ms = ?1 WHERE id = ?2",
                    params![until_unix_ms, alert_id],
                )?;
                Ok(())
            })
            .await
    }

    /// Unresolved alerts whose condition reports its own end, oldest first.
    pub fn query_open(&self) -> Result<Vec<Alert>, StoreError> {
        self.query_where("resolved_at_unix_ms IS NULL AND pairs_with_resolve = 1", [])
    }

    /// Alerts, resolved ones included, snoozed past `now_unix_ms`, oldest
    /// first.
    pub fn query_snoozed(&self, now_unix_ms: i64) -> Result<Vec<Alert>, StoreError> {
        self.query_where("snoozed_until_unix_ms > ?1", [now_unix_ms])
    }

    fn query_where(
        &self,
        condition: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<Alert>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {ALERT_COLUMNS} FROM alerts WHERE {condition} ORDER BY id"
        ))?;
        let rows = stmt
            .query_map(params, Self::alert_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Whether any of the newest `checks` checks of `target_id` recorded up to
    /// `until_unix_ms` got an answer; `None` without any. Later rows come from
    /// a clock that was ahead.
    pub fn answered_recently(
        &self,
        target_id: &str,
        checks: u32,
        until_unix_ms: i64,
    ) -> Result<Option<bool>, StoreError> {
        let conn = self.pool.get()?;
        conn.query_row(
            "SELECT MAX(success) FROM (
                 SELECT success FROM probe_runs
                 WHERE target_id = ?1 AND started_unix_ms <= ?3
                 ORDER BY started_unix_ms DESC, id DESC LIMIT ?2)",
            params![target_id, checks, until_unix_ms],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
    }

    /// Lists alerts fired in `query`'s range newest first; `resolved` filters by state.
    pub fn query_alerts(
        &self,
        query: RowQuery,
        resolved: Option<bool>,
    ) -> Result<Vec<Alert>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {ALERT_COLUMNS} FROM alerts
             WHERE fired_at_unix_ms >= ?1 AND fired_at_unix_ms < ?2
               AND (?3 IS NULL OR (resolved_at_unix_ms IS NOT NULL) = ?3)
             ORDER BY fired_at_unix_ms DESC, id DESC LIMIT ?4"
        ))?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    resolved,
                    query.limit
                ],
                Self::alert_from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// One page of `selection` newest first, with the row count of the
    /// selection and of the selection without its acknowledgement filter.
    pub fn query_page(
        &self,
        selection: AlertSelection,
        offset: u32,
        limit: u32,
    ) -> Result<AlertPageRows, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {ALERT_COLUMNS} FROM alerts WHERE {SELECTION_WHERE}
             ORDER BY fired_at_unix_ms DESC, id DESC LIMIT ?5 OFFSET ?6"
        ))?;
        let alerts = stmt
            .query_map(
                params![
                    selection.range.start_unix_ms(),
                    selection.range.end_unix_ms(),
                    selection.resolved,
                    selection.unacknowledged_only,
                    limit,
                    offset
                ],
                Self::alert_from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(AlertPageRows {
            alerts,
            total: Self::count_with(&conn, selection)?,
            unfiltered_total: Self::count_with(
                &conn,
                AlertSelection {
                    unacknowledged_only: false,
                    ..selection
                },
            )?,
        })
    }

    /// Every alert of `selection` newest first, for callers that filter further in memory.
    pub fn query_selection(&self, selection: AlertSelection) -> Result<Vec<Alert>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {ALERT_COLUMNS} FROM alerts WHERE {SELECTION_WHERE}
             ORDER BY fired_at_unix_ms DESC, id DESC"
        ))?;
        let rows = stmt
            .query_map(
                params![
                    selection.range.start_unix_ms(),
                    selection.range.end_unix_ms(),
                    selection.resolved,
                    selection.unacknowledged_only
                ],
                Self::alert_from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Ids of every alert of `selection`, newest first.
    pub fn matching_ids(&self, selection: AlertSelection) -> Result<Vec<i64>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM alerts WHERE {SELECTION_WHERE}
             ORDER BY fired_at_unix_ms DESC, id DESC"
        ))?;
        let ids = stmt
            .query_map(
                params![
                    selection.range.start_unix_ms(),
                    selection.range.end_unix_ms(),
                    selection.resolved,
                    selection.unacknowledged_only
                ],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    /// Rows of `selection` without its acknowledgement filter.
    pub fn count_ignoring_acknowledgement(
        &self,
        selection: AlertSelection,
    ) -> Result<u32, StoreError> {
        let conn = self.pool.get()?;
        Self::count_with(
            &conn,
            AlertSelection {
                unacknowledged_only: false,
                ..selection
            },
        )
    }

    fn count_with(
        conn: &rusqlite::Connection,
        selection: AlertSelection,
    ) -> Result<u32, StoreError> {
        conn.query_row(
            &format!("SELECT COUNT(*) FROM alerts WHERE {SELECTION_WHERE}"),
            params![
                selection.range.start_unix_ms(),
                selection.range.end_unix_ms(),
                selection.resolved,
                selection.unacknowledged_only
            ],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
    }

    fn alert_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Alert> {
        Ok(Alert {
            id: row.get(0)?,
            rule_id: row.get(1)?,
            fired_at: from_unix_ms(row.get(2)?),
            resolved_at: row.get::<_, Option<i64>>(3)?.map(from_unix_ms),
            severity: row.get(4)?,
            context_json: row.get(5)?,
            acknowledged_at_unix_ms: row.get(6)?,
            acknowledged_by: row.get(7)?,
            snoozed_until_unix_ms: row.get(8)?,
            clear_quietly: row.get(9)?,
        })
    }

    /// Appends an audit row with its rule id and outcome (including a failure reason).
    pub async fn record_action(&self, record: ActionLogRecord) -> Result<(), StoreError> {
        self.writer
            .submit_rows(FLUSH_NOW_ROWS, move |tx| {
                Self::insert_actions(tx, std::slice::from_ref(&record))
            })
            .await
    }

    fn insert_actions(tx: &Transaction<'_>, records: &[ActionLogRecord]) -> rusqlite::Result<()> {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO actions_log
                (rule_id, app_identity_id, action_kind, fired_at_unix_ms, outcome, failure_reason, context_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for record in records {
            let (outcome, failure_reason) = match &record.outcome {
                ActionOutcome::Succeeded => ("succeeded", None),
                ActionOutcome::Failed { reason } => ("failed", Some(reason.as_str())),
            };
            stmt.execute(params![
                record.rule_id,
                record.app_identity_id,
                record.action_kind,
                record.fired_at_unix_ms,
                outcome,
                failure_reason,
                record.context_json
            ])?;
        }
        Ok(())
    }

    /// Lists audit rows in `query`'s range newest first, optionally for one
    /// rule and one action kind.
    pub fn query_actions(
        &self,
        rule_id: Option<&str>,
        action_kind: Option<&str>,
        query: RowQuery,
    ) -> Result<Vec<ActionLogRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT id, rule_id, app_identity_id, action_kind, fired_at_unix_ms, outcome, failure_reason, context_json
             FROM actions_log
             WHERE fired_at_unix_ms >= ?1 AND fired_at_unix_ms < ?2 AND (?3 IS NULL OR rule_id = ?3)
               AND (?5 IS NULL OR action_kind = ?5)
             ORDER BY fired_at_unix_ms DESC, id DESC LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    rule_id,
                    query.limit,
                    action_kind
                ],
                |row| {
                    let outcome = match row.get::<_, String>(5)?.as_str() {
                        "failed" => ActionOutcome::Failed {
                            reason: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                        },
                        _ => ActionOutcome::Succeeded,
                    };
                    Ok(ActionLogRow {
                        id: row.get(0)?,
                        record: ActionLogRecord {
                            rule_id: row.get(1)?,
                            app_identity_id: row.get(2)?,
                            action_kind: row.get(3)?,
                            fired_at_unix_ms: row.get(4)?,
                            outcome,
                            context_json: row.get(7)?,
                        },
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::TimeRange;
    use crate::test_support::open_test_store;

    #[tokio::test]
    async fn checks_recorded_by_a_clock_that_was_ahead_do_not_count_as_recent() {
        let store = open_test_store().await;
        store
            .writer()
            .submit(|tx| {
                tx.execute_batch(
                    "INSERT INTO probe_runs (target_id, started_unix_ms, success)
                     VALUES ('t', 1000, 1), ('t', 2000, 0), ('t', 900000, 1);",
                )
            })
            .await
            .expect("seed");
        let alerts = store.alerts();
        let answered = |checks| alerts.answered_recently("t", checks, 2_000).expect("read");
        assert_eq!(answered(1), Some(false));
        assert_eq!(answered(2), Some(true));
    }

    #[tokio::test]
    async fn action_log_round_trips_rule_and_outcome_with_filters() {
        let store = open_test_store().await;
        let identity = uplink_core::identity::AppIdentity::new(
            "/usr/bin/app",
            None,
            None,
            uplink_core::time::now(),
        );
        store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("identity");

        let full = ActionLogRecord {
            rule_id: Some("r1".into()),
            app_identity_id: Some(identity.id.clone()),
            action_kind: "notify".into(),
            fired_at_unix_ms: 2_000,
            outcome: ActionOutcome::Failed {
                reason: "webhook 500".into(),
            },
            context_json: Some(r#"{"channel_id":"hook"}"#.into()),
        };
        let sparse = ActionLogRecord {
            rule_id: None,
            app_identity_id: None,
            action_kind: "notify".into(),
            fired_at_unix_ms: 1_000,
            outcome: ActionOutcome::Succeeded,
            context_json: None,
        };
        let repo = store.alerts();
        repo.record_action(sparse.clone()).await.expect("sparse");
        repo.record_action(full.clone()).await.expect("full");

        let all = RowQuery::new(TimeRange::from_unix_ms(0, 10_000), 100);
        let acknowledge = ActionLogRecord {
            action_kind: "acknowledge".into(),
            fired_at_unix_ms: 500,
            ..sparse.clone()
        };
        repo.record_action(acknowledge.clone()).await.expect("ack");

        let records: Vec<_> = repo
            .query_actions(None, None, all)
            .expect("all")
            .into_iter()
            .map(|row| row.record)
            .collect();
        assert_eq!(records, vec![full.clone(), sparse.clone(), acknowledge]);

        let notify_only = repo
            .query_actions(None, Some("notify"), all)
            .expect("by kind");
        assert_eq!(notify_only.len(), 2);

        let by_rule = repo.query_actions(Some("r1"), None, all).expect("by rule");
        assert_eq!(by_rule.len(), 1);
        assert_eq!(by_rule[0].record, full);

        let window = RowQuery::new(TimeRange::from_unix_ms(1_000, 3_000), 1);
        let limited = repo.query_actions(None, None, window).expect("window");
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].record.fired_at_unix_ms, 2_000);
    }

    #[tokio::test]
    async fn query_alerts_filters_by_range_state_and_limit_newest_first() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let fire = |rule: &str, ms: i64| NewAlert {
            rule_id: rule.into(),
            fired_at: crate::timeutil::from_unix_ms(ms),
            severity: "warning".into(),
            context_json: None,
            pairs_with_resolve: false,
        };
        let old = repo.fire(fire("a", 1_000)).await.expect("old");
        let resolved = repo.fire(fire("b", 2_000)).await.expect("resolved");
        let firing = repo.fire(fire("c", 3_000)).await.expect("firing");
        repo.resolve(resolved, crate::timeutil::from_unix_ms(2_500))
            .await
            .expect("resolve");

        let ids = |query, state| -> Vec<i64> {
            repo.query_alerts(query, state)
                .expect("query")
                .into_iter()
                .map(|alert| alert.id)
                .collect()
        };
        let all = RowQuery::new(TimeRange::from_unix_ms(0, 10_000), 100);
        assert_eq!(ids(all, None), vec![firing, resolved, old]);
        assert_eq!(ids(all, Some(true)), vec![resolved]);
        assert_eq!(ids(all, Some(false)), vec![firing, old]);
        let window = RowQuery::new(TimeRange::from_unix_ms(1_000, 3_000), 1);
        assert_eq!(ids(window, None), vec![resolved]);
        assert_eq!(
            repo.query_alerts(all, Some(true)).expect("row")[0],
            repo.get(resolved).expect("get").expect("exists")
        );
    }

    #[tokio::test]
    async fn pages_cover_the_selection_in_stable_order_with_both_totals() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let mut ids = Vec::new();
        for n in 0..60_i64 {
            let id = repo
                .fire(NewAlert {
                    rule_id: "r".into(),
                    fired_at: crate::timeutil::from_unix_ms(1_000 + n / 2),
                    severity: "warning".into(),
                    context_json: None,
                    pairs_with_resolve: false,
                })
                .await
                .expect("fire");
            ids.push(id);
        }
        // Newest first: even-indexed ids acknowledged, first ten resolved.
        for (n, id) in ids.iter().enumerate() {
            if n % 2 == 0 {
                repo.acknowledge(*id, 5_000, None).await.expect("ack");
            }
            if n < 10 {
                repo.resolve(*id, crate::timeutil::from_unix_ms(9_000))
                    .await
                    .expect("resolve");
            }
        }
        let selection = AlertSelection {
            range: TimeRange::from_unix_ms(0, 10_000),
            resolved: None,
            unacknowledged_only: false,
        };
        let newest_first: Vec<i64> = ids.iter().rev().copied().collect();

        let first = repo.query_page(selection, 0, 25).expect("page 1");
        let second = repo.query_page(selection, 25, 25).expect("page 2");
        let last = repo.query_page(selection, 50, 25).expect("page 3");
        let page_ids = |rows: &AlertPageRows| rows.alerts.iter().map(|a| a.id).collect::<Vec<_>>();
        assert_eq!(page_ids(&first), newest_first[..25]);
        assert_eq!(page_ids(&second), newest_first[25..50]);
        assert_eq!(page_ids(&last), newest_first[50..]);
        assert_eq!((last.total, last.unfiltered_total), (60, 60));

        let beyond = repo.query_page(selection, 75, 25).expect("beyond");
        assert!(beyond.alerts.is_empty());
        assert_eq!((beyond.total, beyond.unfiltered_total), (60, 60));

        let unacked = AlertSelection {
            unacknowledged_only: true,
            ..selection
        };
        let page = repo.query_page(unacked, 0, 25).expect("unacked");
        assert_eq!((page.total, page.unfiltered_total), (30, 60));
        assert!(page
            .alerts
            .iter()
            .all(|a| a.acknowledged_at_unix_ms.is_none()));
        let tail = repo.query_page(unacked, 25, 25).expect("unacked tail");
        assert_eq!(tail.alerts.len(), 5);

        let firing = AlertSelection {
            resolved: Some(false),
            unacknowledged_only: true,
            ..selection
        };
        let page = repo.query_page(firing, 0, 100).expect("firing");
        assert_eq!((page.total, page.unfiltered_total), (25, 50));
        assert_eq!(repo.matching_ids(firing).expect("ids").len(), 25);
        assert_eq!(repo.query_selection(firing).expect("rows").len(), 25);
        assert_eq!(repo.count_ignoring_acknowledgement(firing).expect("n"), 50);

        let resolved = AlertSelection {
            resolved: Some(true),
            ..selection
        };
        assert_eq!(repo.query_page(resolved, 0, 5).expect("resolved").total, 10);
    }

    #[tokio::test]
    async fn acknowledgement_and_snooze_round_trip_and_only_live_snoozes_are_selected() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let fire = |ms: i64| NewAlert {
            rule_id: "r".into(),
            fired_at: crate::timeutil::from_unix_ms(ms),
            severity: "warning".into(),
            context_json: None,
            pairs_with_resolve: false,
        };
        let acked = repo.fire(fire(1_000)).await.expect("acked");
        let acked_resolved = repo.fire(fire(2_000)).await.expect("acked resolved");
        let snoozed = repo.fire(fire(3_000)).await.expect("snoozed");
        let expired = repo.fire(fire(4_000)).await.expect("expired");
        let plain = repo.fire(fire(5_000)).await.expect("plain");

        repo.acknowledge(acked, 1_100, Some("S-1-5-21-1".into()))
            .await
            .expect("ack");
        repo.acknowledge(acked_resolved, 2_100, None)
            .await
            .expect("ack");
        repo.resolve(acked_resolved, crate::timeutil::from_unix_ms(2_200))
            .await
            .expect("resolve");
        repo.set_snooze(snoozed, Some(10_000))
            .await
            .expect("snooze");
        repo.set_snooze(expired, Some(9_000)).await.expect("snooze");

        let row = repo.get(acked).expect("get").expect("exists");
        assert_eq!(row.acknowledged_at_unix_ms, Some(1_100));
        assert_eq!(row.acknowledged_by.as_deref(), Some("S-1-5-21-1"));
        assert_eq!(row.snoozed_until_unix_ms, None);
        let plain_row = repo.get(plain).expect("get").expect("exists");
        assert_eq!(
            (
                plain_row.acknowledged_at_unix_ms,
                plain_row.snoozed_until_unix_ms
            ),
            (None, None)
        );

        let ids = |now| -> Vec<i64> {
            repo.query_snoozed(now)
                .expect("snoozed")
                .into_iter()
                .map(|alert| alert.id)
                .collect()
        };
        assert_eq!(ids(9_500), vec![snoozed]);
        repo.set_snooze(snoozed, None).await.expect("unsnooze");
        assert_eq!(ids(0), vec![expired]);
    }

    #[tokio::test]
    async fn open_alerts_are_the_unresolved_ones_whose_condition_reports_its_end() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let fire = |ms: i64, pairs_with_resolve: bool| NewAlert {
            rule_id: "r".into(),
            fired_at: crate::timeutil::from_unix_ms(ms),
            severity: "warning".into(),
            context_json: None,
            pairs_with_resolve,
        };
        // Equal rule and time: the id returned is the row just written.
        let first = repo.fire(fire(1_000, true)).await.expect("first");
        let second = repo.fire(fire(1_000, true)).await.expect("second");
        let one_off = repo.fire(fire(1_000, false)).await.expect("one-off");
        let third = repo.fire(fire(2_000, true)).await.expect("third");
        assert!(first < second && second < one_off && one_off < third);

        let open = || -> Vec<i64> {
            repo.query_open()
                .expect("open")
                .into_iter()
                .map(|alert| alert.id)
                .collect()
        };
        assert_eq!(open(), vec![first, second, third]);
        let at = crate::timeutil::from_unix_ms(3_000);
        repo.resolve_many(vec![first, third], at)
            .await
            .expect("resolve many");
        assert_eq!(open(), vec![second]);
        assert_eq!(
            repo.get(third).expect("get").expect("row").resolved_at,
            Some(at)
        );
    }

    #[tokio::test]
    async fn alert_writes_do_not_wait_for_the_flush_interval() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = crate::StoreConfig::at_path(dir.path().join("store.db"));
        config.writer_batch.flush_interval = std::time::Duration::from_secs(3_600);
        let store = crate::Store::open(config).await.expect("open");
        let repo = store.alerts();
        let writes = async {
            let id = repo
                .fire(NewAlert {
                    rule_id: "r".into(),
                    fired_at: crate::timeutil::from_unix_ms(1_000),
                    severity: "warning".into(),
                    context_json: None,
                    pairs_with_resolve: true,
                })
                .await
                .expect("fire");
            repo.acknowledge(id, 1_100, None).await.expect("ack");
            repo.set_snooze(id, Some(9_000)).await.expect("snooze");
            repo.record_action(audit("notify", None))
                .await
                .expect("audit");
            repo.resolve(id, crate::timeutil::from_unix_ms(2_000))
                .await
                .expect("resolve");
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), writes)
            .await
            .expect("each write commits at once");
    }

    /// Inserts `count` firing alerts in one write and returns their ids, ascending.
    async fn insert_alerts(store: &crate::Store, count: i64) -> Vec<i64> {
        store
            .writer()
            .submit(move |tx| {
                let mut stmt = tx.prepare(
                    "INSERT INTO alerts (rule_id, fired_at_unix_ms, severity) VALUES ('r', ?1, 'warning')",
                )?;
                for n in 0..count {
                    stmt.execute(params![1_000 + n])?;
                }
                Ok(())
            })
            .await
            .expect("insert alerts");
        let all = RowQuery::new(TimeRange::from_unix_ms(0, i64::MAX), u32::MAX);
        let mut ids: Vec<i64> = store
            .alerts()
            .query_alerts(all, None)
            .expect("ids")
            .into_iter()
            .map(|alert| alert.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn audit(kind: &str, app_identity_id: Option<&str>) -> ActionLogRecord {
        ActionLogRecord {
            rule_id: Some("r".into()),
            app_identity_id: app_identity_id.map(str::to_string),
            action_kind: kind.into(),
            fired_at_unix_ms: 7_000,
            outcome: ActionOutcome::Succeeded,
            context_json: None,
        }
    }

    fn audit_count(repo: &AlertsRepo, kind: &str) -> usize {
        let all = RowQuery::new(TimeRange::from_unix_ms(0, i64::MAX), u32::MAX);
        repo.query_actions(None, Some(kind), all)
            .expect("audits")
            .len()
    }

    #[tokio::test]
    async fn get_many_reads_across_id_chunks_and_skips_missing_ids() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let ids = insert_alerts(&store, 1_203).await;
        let mut wanted = ids.clone();
        wanted.extend([-1, ids[0], i64::MAX]);
        wanted.reverse();

        let alerts = repo.get_many(&wanted).expect("get many");
        assert_eq!(alerts.iter().map(|a| a.id).collect::<Vec<_>>(), ids);
        assert_eq!(alerts[700], repo.get(ids[700]).expect("get").expect("row"));
        assert!(repo.get_many(&[]).expect("none").is_empty());
    }

    #[tokio::test]
    async fn acknowledge_many_updates_every_alert_and_audits_each_in_one_transaction() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let ids = insert_alerts(&store, 600).await;
        let (chosen, untouched) = ids.split_at(550);

        repo.acknowledge_many(
            chosen.to_vec(),
            5_000,
            Some("S-1-5-21-9".into()),
            chosen.iter().map(|_| audit("acknowledge", None)).collect(),
        )
        .await
        .expect("acknowledge many");
        for alert in repo.get_many(&ids).expect("rows") {
            let expected = match chosen.contains(&alert.id) {
                true => (Some(5_000), Some("S-1-5-21-9")),
                false => (None, None),
            };
            assert_eq!(
                (
                    alert.acknowledged_at_unix_ms,
                    alert.acknowledged_by.as_deref()
                ),
                expected
            );
        }
        assert_eq!(audit_count(&repo, "acknowledge"), 550);

        // An audit row the schema refuses rolls back the updates written with it.
        let refused = repo
            .acknowledge_many(
                untouched.to_vec(),
                6_000,
                None,
                vec![audit("acknowledge", Some("no-such-identity"))],
            )
            .await;
        assert!(matches!(refused, Err(StoreError::WriteFailed(_))));
        assert!(repo
            .get_many(untouched)
            .expect("rows")
            .iter()
            .all(|alert| alert.acknowledged_at_unix_ms.is_none()));
        assert_eq!(audit_count(&repo, "acknowledge"), 550);
    }

    #[tokio::test]
    async fn set_snooze_many_sets_and_clears_deadlines_with_their_audits() {
        let store = open_test_store().await;
        let repo = store.alerts();
        let ids = insert_alerts(&store, 30).await;
        let (chosen, rest) = ids.split_at(20);

        repo.set_snooze_many(
            chosen.to_vec(),
            Some(9_000),
            chosen.iter().map(|_| audit("snooze", None)).collect(),
        )
        .await
        .expect("snooze many");
        let snoozed = |alert_ids: &[i64]| -> Vec<Option<i64>> {
            repo.get_many(alert_ids)
                .expect("rows")
                .into_iter()
                .map(|alert| alert.snoozed_until_unix_ms)
                .collect()
        };
        assert_eq!(snoozed(chosen), vec![Some(9_000); 20]);
        assert_eq!(snoozed(rest), vec![None; 10]);

        repo.set_snooze_many(chosen[..5].to_vec(), None, vec![audit("unsnooze", None)])
            .await
            .expect("unsnooze many");
        assert_eq!(snoozed(&chosen[..5]), vec![None; 5]);
        assert_eq!(snoozed(&chosen[5..]), vec![Some(9_000); 15]);
        assert_eq!(
            (audit_count(&repo, "snooze"), audit_count(&repo, "unsnooze")),
            (20, 1)
        );
    }

    #[tokio::test]
    async fn fire_then_resolve_updates_resolved_at() {
        let store = open_test_store().await;
        let fired_at = uplink_core::time::now();
        let id = store
            .alerts()
            .fire(NewAlert {
                rule_id: "cpu-high".to_string(),
                fired_at,
                severity: "warning".to_string(),
                context_json: Some("{}".to_string()),
                pairs_with_resolve: false,
            })
            .await
            .expect("fire alert");

        let alert = store.alerts().get(id).expect("get").expect("alert exists");
        assert!(alert.resolved_at.is_none());

        // Storage is millisecond-precision (see `crate::timeutil`); compare
        // via an ms round trip so sub-ms noise on `resolved_at` (e.g. from
        // `Timestamp::now_utc()`-derived offsets) doesn't fail equality.
        let resolved_at = crate::timeutil::from_unix_ms(crate::timeutil::to_unix_ms(
            fired_at + time::Duration::seconds(30),
        ));
        store
            .alerts()
            .resolve(id, resolved_at)
            .await
            .expect("resolve");
        let resolved = store.alerts().get(id).expect("get").expect("alert exists");
        assert_eq!(resolved.resolved_at, Some(resolved_at));
    }
}
