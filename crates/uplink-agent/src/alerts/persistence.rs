//! Persistence seam for alert lifecycle rows and the actions audit log.
//!
//! Kept as traits - not a direct call from [`crate::alerts::lifecycle`] into
//! `uplink-store` - so the evaluation/lifecycle/dispatch logic in this module
//! has unit tests that don't need a real SQLite file (see
//! `crate::alerts::test_support::InMemoryPersistence`).
//!
//! [`StoreAlertsPersistence`] is the real implementation over
//! `Store::alerts()`. Audit rows use the `actions_log` `rule_id`, `outcome`
//! and `failure_reason` columns; `context_json` holds the serialised
//! [`Action`]. Rows written before those columns existed packed rule id,
//! action and outcome into `context_json`, and are decoded from there.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uplink_core::action::{Action, ActionOutcome};
use uplink_core::time::Timestamp;
use uplink_proto::alerts::{
    ActionLogEntry, AlertContext, AlertFilter, AlertPage, AlertPageRequest, AlertRecord,
    AlertState, Rule, Severity,
};
use uplink_proto::query::{EventQuery, TimeRange, UnixMs};
use uplink_store::repos::alerts::{
    ActionLogRecord, ActionLogRow, Alert, AlertSelection, AlertsRepo, NewAlert,
};

use super::lifecycle::OpenAlert;
use super::peer_names::PeerNames;
use crate::runtime::persistence::StoreBridge;

#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("store error: {0}")]
    Store(#[from] uplink_store::StoreError),
    #[error("serialisation error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("actions_log row {0} has no recorded action")]
    MissingAction(i64),
}

/// Writes/updates `alerts` lifecycle rows. Implemented by
/// [`StoreAlertsPersistence`] for real use and by an in-memory double for
/// tests (`crate::alerts::test_support`).
#[async_trait]
pub trait AlertsPersistence: Send + Sync {
    /// Records a new fired alert, returning the row id used to later resolve
    /// it and to key `actions_log` entries dispatched for it.
    /// `pairs_with_resolve` marks an alert whose condition reports its own
    /// end; only those are open again after a restart.
    async fn record_fired(
        &self,
        rule_id: &str,
        severity: Severity,
        context: &AlertContext,
        fired_unix_ms: UnixMs,
        notifications_suppressed: bool,
        pairs_with_resolve: bool,
    ) -> Result<i64, PersistenceError>;

    async fn record_resolved(
        &self,
        alert_id: i64,
        resolved_unix_ms: UnixMs,
    ) -> Result<(), PersistenceError>;

    /// Resolves every alert of `alert_ids` in one write.
    async fn record_many_resolved(
        &self,
        alert_ids: &[i64],
        resolved_unix_ms: UnixMs,
    ) -> Result<(), PersistenceError>;
}

/// One executed [`Action`], ready to audit to `actions_log`.
#[derive(Debug, Clone)]
pub struct AuditedAction {
    pub rule_id: Option<String>,
    pub app_identity_id: Option<String>,
    pub action: Action,
    pub outcome: ActionOutcome,
    pub dispatched_unix_ms: UnixMs,
}

/// Audits every dispatched [`Action`] - see
/// [`crate::alerts::notify::ActionDispatcher`], which calls this once per
/// action regardless of the resulting [`ActionOutcome`].
#[async_trait]
pub trait ActionsAudit: Send + Sync {
    async fn log_action(&self, entry: AuditedAction) -> Result<(), PersistenceError>;
}

/// `uplink-store`-backed implementation of both persistence traits, wrapping
/// a single [`AlertsRepo`] (`Store::alerts()`).
#[derive(Clone)]
pub struct StoreAlertsPersistence {
    repo: AlertsRepo,
}

impl StoreAlertsPersistence {
    pub fn new(repo: AlertsRepo) -> Self {
        Self { repo }
    }

    /// Rebuilds the wire record for one `alerts` row.
    pub fn record(&self, alert_id: i64) -> Result<Option<AlertRecord>, PersistenceError> {
        self.repo.get(alert_id)?.map(Self::alert_record).transpose()
    }

    /// The records of `alert_ids` that exist, by ascending id.
    pub fn records(&self, alert_ids: &[i64]) -> Result<Vec<AlertRecord>, PersistenceError> {
        self.repo
            .get_many(alert_ids)?
            .into_iter()
            .map(Self::alert_record)
            .collect()
    }

    /// Alerts fired in `query`'s range, newest first, optionally in one state.
    pub fn alerts(
        &self,
        query: EventQuery,
        state: Option<AlertState>,
    ) -> Result<Vec<AlertRecord>, PersistenceError> {
        let resolved = state.map(|state| state == AlertState::Resolved);
        self.repo
            .query_alerts(StoreBridge::rows(query), resolved)?
            .into_iter()
            .map(Self::alert_record)
            .collect()
    }

    /// One page of the alerts `request` selects, newest first. Free text is matched here because
    /// rule names live in the agent's configuration, not in the store.
    pub fn alerts_page(
        &self,
        request: &AlertPageRequest,
        rules: &[Rule],
    ) -> Result<AlertPage, PersistenceError> {
        let selection = Self::selection(&request.filter, request.range);
        let offset = request.offset as usize;
        let limit = request.effective_limit() as usize;
        if Self::terms(&request.filter).is_none() {
            let rows =
                self.repo
                    .query_page(selection, request.offset, request.effective_limit())?;
            return Ok(AlertPage {
                records: rows
                    .alerts
                    .into_iter()
                    .map(Self::alert_record)
                    .collect::<Result<_, _>>()?,
                total: rows.total,
                unfiltered_total: rows.unfiltered_total,
            });
        }
        let matching = self.matching(&request.filter, request.range, rules)?;
        Ok(AlertPage {
            total: u32::try_from(matching.len()).unwrap_or(u32::MAX),
            records: matching.into_iter().skip(offset).take(limit).collect(),
            unfiltered_total: self.repo.count_ignoring_acknowledgement(selection)?,
        })
    }

    /// Every alert fired in `range` that `filter` selects, newest first: the rows a paged read
    /// with the same filter and range lists across all its pages.
    pub fn matching(
        &self,
        filter: &AlertFilter,
        range: TimeRange,
        rules: &[Rule],
    ) -> Result<Vec<AlertRecord>, PersistenceError> {
        let records = self
            .repo
            .query_selection(Self::selection(filter, range))?
            .into_iter()
            .map(Self::alert_record);
        let Some(terms) = Self::terms(filter) else {
            return records.collect();
        };
        records
            .filter(|record| {
                record
                    .as_ref()
                    .map_or(true, |record| Self::text_matches(record, rules, terms))
            })
            .collect()
    }

    fn selection(filter: &AlertFilter, range: TimeRange) -> AlertSelection {
        AlertSelection {
            range: StoreBridge::range(range),
            resolved: filter.state.map(|state| state == AlertState::Resolved),
            unacknowledged_only: filter.unacknowledged_only,
        }
    }

    /// The filter's free text, unless it has no terms.
    fn terms(filter: &AlertFilter) -> Option<&str> {
        filter
            .text
            .as_deref()
            .filter(|text| !text.trim().is_empty())
    }

    /// Whether every whitespace-separated term of `terms` appears, ignoring case, in one of the
    /// record's searchable texts.
    fn text_matches(record: &AlertRecord, rules: &[Rule], terms: &str) -> bool {
        let rule_name = rules
            .iter()
            .find(|rule| rule.id == record.rule_id)
            .map_or(record.rule_id.as_str(), |rule| rule.name.as_str());
        let mut haystack = vec![
            record.context.summary.as_str(),
            rule_name,
            match record.severity {
                Severity::Info => "Info",
                Severity::Warning => "Warning",
                Severity::Critical => "Critical",
            },
            match record.state {
                AlertState::Firing => "Active",
                AlertState::Resolved => "Cleared",
            },
            record.acknowledged_by.as_deref().unwrap_or_default(),
            record.acknowledged_by_name.as_deref().unwrap_or_default(),
            record.context.dedup_key.as_str(),
        ];
        haystack.extend(record.context.details.values().map(String::as_str));
        let haystack = haystack.join(" ").to_lowercase();
        terms
            .split_whitespace()
            .all(|term| haystack.contains(&term.to_lowercase()))
    }

    /// Notification audit rows in `query`'s range, newest first.
    pub fn actions_log(&self, query: EventQuery) -> Result<Vec<ActionLogEntry>, PersistenceError> {
        let notify = action_kind_label(&Action::Notify {
            channel_id: String::new(),
        });
        self.repo
            .query_actions(None, Some(notify), StoreBridge::rows(query))?
            .into_iter()
            .map(Self::action_entry)
            .collect()
    }

    pub async fn acknowledge(
        &self,
        alert_id: i64,
        at_unix_ms: UnixMs,
        by: Option<String>,
    ) -> Result<(), PersistenceError> {
        Ok(self.repo.acknowledge(alert_id, at_unix_ms, by).await?)
    }

    /// Sets (`Some`) or clears (`None`) an alert's snooze deadline.
    pub async fn snooze(
        &self,
        alert_id: i64,
        until_unix_ms: Option<UnixMs>,
    ) -> Result<(), PersistenceError> {
        Ok(self.repo.set_snooze(alert_id, until_unix_ms).await?)
    }

    /// Acknowledges every alert of `alert_ids` and writes `audits` in one store write.
    pub async fn acknowledge_many(
        &self,
        alert_ids: Vec<i64>,
        at_unix_ms: UnixMs,
        by: Option<String>,
        audits: Vec<ActionLogRecord>,
    ) -> Result<(), PersistenceError> {
        Ok(self
            .repo
            .acknowledge_many(alert_ids, at_unix_ms, by, audits)
            .await?)
    }

    /// Sets or clears the snooze deadline of every alert of `alert_ids` and writes `audits` in one
    /// store write.
    pub async fn snooze_many(
        &self,
        alert_ids: Vec<i64>,
        until_unix_ms: Option<UnixMs>,
        audits: Vec<ActionLogRecord>,
    ) -> Result<(), PersistenceError> {
        Ok(self
            .repo
            .set_snooze_many(alert_ids, until_unix_ms, audits)
            .await?)
    }

    /// Unresolved alerts whose condition reports its own end, oldest first.
    /// A row that cannot be decoded is skipped, so it cannot keep the rest
    /// from loading.
    pub fn open_alerts(&self) -> Result<Vec<OpenAlert>, PersistenceError> {
        let rows = self.repo.query_open()?;
        Ok(rows
            .into_iter()
            .filter_map(|alert| {
                let context = Self::readable_context(&alert)?;
                Some(OpenAlert {
                    alert_id: alert.id,
                    rule_id: alert.rule_id,
                    dedup_key: context.dedup_key,
                    details: context.details,
                    acknowledged: alert.acknowledged_at_unix_ms.is_some(),
                    clear_quietly: alert.clear_quietly,
                })
            })
            .collect())
    }

    /// Dedup key and deadline of every snooze still running at `now_unix_ms`,
    /// oldest alert first.
    pub fn snoozes(&self, now_unix_ms: UnixMs) -> Result<Vec<(String, UnixMs)>, PersistenceError> {
        let rows = self.repo.query_snoozed(now_unix_ms)?;
        Ok(rows
            .into_iter()
            .filter_map(|alert| {
                let context = Self::readable_context(&alert)?;
                Some((context.dedup_key, alert.snoozed_until_unix_ms?))
            })
            .collect())
    }

    /// Dedup key and time of every alert fired in `range`.
    pub fn fired_in(&self, range: TimeRange) -> Result<Vec<(String, UnixMs)>, PersistenceError> {
        let rows = self
            .repo
            .query_alerts(StoreBridge::rows(EventQuery::new(range, u32::MAX)), None)?;
        Ok(rows
            .into_iter()
            .filter_map(|alert| {
                let context = Self::readable_context(&alert)?;
                Some((context.dedup_key, to_unix_ms(alert.fired_at)))
            })
            .collect())
    }

    /// Whether any of the newest `checks` checks of a reachability target
    /// recorded up to `until_unix_ms` got an answer; `None` without any.
    pub fn answered_recently(
        &self,
        target_id: &str,
        checks: u32,
        until_unix_ms: UnixMs,
    ) -> Result<Option<bool>, PersistenceError> {
        Ok(self
            .repo
            .answered_recently(target_id, checks, until_unix_ms)?)
    }

    fn readable_context(alert: &Alert) -> Option<AlertContext> {
        let json = alert.context_json.as_deref()?;
        match serde_json::from_str::<StoredContext>(json) {
            Ok(stored) => Some(stored.context),
            Err(err) => {
                tracing::warn!(alert_id = alert.id, %err, "saved alert not readable");
                None
            }
        }
    }

    /// Audits an acknowledge/snooze/unsnooze of `record` in `actions_log`;
    /// these rows stay out of [`Self::actions_log`].
    pub async fn audit_suppression(
        &self,
        action_kind: &str,
        record: &AlertRecord,
        at_unix_ms: UnixMs,
        context: serde_json::Value,
    ) -> Result<(), PersistenceError> {
        self.repo
            .record_action(Self::suppression_audit(
                action_kind,
                record,
                at_unix_ms,
                context,
            ))
            .await?;
        Ok(())
    }

    /// The `actions_log` row [`Self::audit_suppression`] writes.
    pub fn suppression_audit(
        action_kind: &str,
        record: &AlertRecord,
        at_unix_ms: UnixMs,
        context: serde_json::Value,
    ) -> ActionLogRecord {
        ActionLogRecord {
            rule_id: Some(record.rule_id.clone()),
            app_identity_id: None,
            action_kind: action_kind.to_string(),
            fired_at_unix_ms: at_unix_ms,
            outcome: ActionOutcome::Succeeded,
            context_json: Some(context.to_string()),
        }
    }

    fn alert_record(alert: Alert) -> Result<AlertRecord, PersistenceError> {
        let stored: StoredContext = match alert.context_json.as_deref() {
            Some(json) => serde_json::from_str(json)?,
            None => StoredContext::default(),
        };
        let acknowledged_by_name = alert
            .acknowledged_by
            .as_deref()
            .and_then(|actor| PeerNames::global().resolve(actor));
        Ok(AlertRecord {
            id: alert.id,
            rule_id: alert.rule_id,
            severity: severity_from_label(&alert.severity),
            state: if alert.resolved_at.is_some() {
                AlertState::Resolved
            } else {
                AlertState::Firing
            },
            fired_unix_ms: to_unix_ms(alert.fired_at),
            resolved_unix_ms: alert.resolved_at.map(to_unix_ms),
            context: stored.context,
            notifications_suppressed: stored.notifications_suppressed,
            acknowledged_at_unix_ms: alert.acknowledged_at_unix_ms,
            acknowledged_by: alert.acknowledged_by,
            snoozed_until_unix_ms: alert.snoozed_until_unix_ms,
            acknowledged_by_name,
        })
    }

    fn action_entry(row: ActionLogRow) -> Result<ActionLogEntry, PersistenceError> {
        let json = row
            .record
            .context_json
            .as_deref()
            .ok_or(PersistenceError::MissingAction(row.id))?;
        let (action, rule_id, outcome) = match serde_json::from_str(json)? {
            StoredAction::Current(action) => (action, row.record.rule_id, row.record.outcome),
            StoredAction::Packed {
                rule_id,
                action,
                outcome,
            } => (action, rule_id, outcome),
        };
        Ok(ActionLogEntry {
            id: row.id,
            rule_id,
            app_identity_id: row.record.app_identity_id,
            action,
            outcome,
            dispatched_unix_ms: row.record.fired_at_unix_ms,
        })
    }
}

#[async_trait]
impl AlertsPersistence for StoreAlertsPersistence {
    async fn record_fired(
        &self,
        rule_id: &str,
        severity: Severity,
        context: &AlertContext,
        fired_unix_ms: UnixMs,
        notifications_suppressed: bool,
        pairs_with_resolve: bool,
    ) -> Result<i64, PersistenceError> {
        let context_json = serde_json::to_string(&PersistedContext {
            context,
            notifications_suppressed,
        })?;
        let id = self
            .repo
            .fire(NewAlert {
                rule_id: rule_id.to_string(),
                fired_at: from_unix_ms(fired_unix_ms),
                severity: severity_label(severity).to_string(),
                context_json: Some(context_json),
                pairs_with_resolve,
            })
            .await?;
        Ok(id)
    }

    async fn record_resolved(
        &self,
        alert_id: i64,
        resolved_unix_ms: UnixMs,
    ) -> Result<(), PersistenceError> {
        self.repo
            .resolve(alert_id, from_unix_ms(resolved_unix_ms))
            .await?;
        Ok(())
    }

    async fn record_many_resolved(
        &self,
        alert_ids: &[i64],
        resolved_unix_ms: UnixMs,
    ) -> Result<(), PersistenceError> {
        self.repo
            .resolve_many(alert_ids.to_vec(), from_unix_ms(resolved_unix_ms))
            .await?;
        Ok(())
    }
}

#[async_trait]
impl ActionsAudit for StoreAlertsPersistence {
    async fn log_action(&self, entry: AuditedAction) -> Result<(), PersistenceError> {
        self.repo
            .record_action(ActionLogRecord {
                context_json: Some(serde_json::to_string(&entry.action)?),
                action_kind: action_kind_label(&entry.action).to_string(),
                rule_id: entry.rule_id,
                app_identity_id: entry.app_identity_id,
                fired_at_unix_ms: entry.dispatched_unix_ms,
                outcome: entry.outcome,
            })
            .await?;
        Ok(())
    }
}

fn from_unix_ms(ms: UnixMs) -> Timestamp {
    Timestamp::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

fn to_unix_ms(ts: Timestamp) -> UnixMs {
    (ts.unix_timestamp_nanos() / 1_000_000) as UnixMs
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Critical => "critical",
    }
}

fn severity_from_label(label: &str) -> Severity {
    match label {
        "critical" => Severity::Critical,
        "warning" => Severity::Warning,
        _ => Severity::Info,
    }
}

fn action_kind_label(action: &Action) -> &'static str {
    match action {
        Action::Notify { .. } => "notify",
    }
}

#[derive(Serialize)]
struct PersistedContext<'a> {
    context: &'a AlertContext,
    notifications_suppressed: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredContext {
    context: AlertContext,
    notifications_suppressed: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredAction {
    Current(Action),
    Packed {
        rule_id: Option<String>,
        action: Action,
        outcome: ActionOutcome,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::TempStore;
    use std::collections::BTreeMap;
    use uplink_proto::query::TimeRange;

    fn context() -> AlertContext {
        AlertContext {
            summary: "endpoint down".into(),
            dedup_key: "r1|t1".into(),
            details: BTreeMap::new(),
        }
    }

    fn all() -> EventQuery {
        EventQuery::new(TimeRange::new(0, i64::MAX), 100)
    }

    #[tokio::test]
    async fn fires_resolves_and_lists_alerts_by_state() {
        let temp = TempStore::open().await;
        let persistence = StoreAlertsPersistence::new(temp.store.alerts());
        let resolved = persistence
            .record_fired("r1", Severity::Warning, &context(), 1_000, false, true)
            .await
            .expect("record fired");
        persistence
            .record_resolved(resolved, 2_000)
            .await
            .expect("record resolved");
        let firing = persistence
            .record_fired("r2", Severity::Critical, &context(), 3_000, true, true)
            .await
            .expect("record fired");

        let record = persistence
            .record(resolved)
            .unwrap()
            .expect("record exists");
        assert_eq!(record.state, AlertState::Resolved);
        assert_eq!(
            (record.fired_unix_ms, record.resolved_unix_ms),
            (1_000, Some(2_000))
        );
        assert_eq!(record.severity, Severity::Warning);
        assert_eq!(record.context, context());

        let ids = |state| -> Vec<i64> {
            persistence
                .alerts(all(), state)
                .unwrap()
                .into_iter()
                .map(|alert| alert.id)
                .collect()
        };
        assert_eq!(ids(None), vec![firing, resolved]);
        assert_eq!(ids(Some(AlertState::Resolved)), vec![resolved]);
        assert_eq!(ids(Some(AlertState::Firing)), vec![firing]);
        assert_eq!(
            persistence.alerts(all(), Some(AlertState::Firing)).unwrap()[0],
            persistence.record(firing).unwrap().unwrap()
        );
    }

    #[tokio::test]
    async fn acknowledgement_and_snooze_read_back_and_their_audits_stay_out_of_the_actions_log() {
        let temp = TempStore::open().await;
        let persistence = StoreAlertsPersistence::new(temp.store.alerts());
        let id = persistence
            .record_fired("r1", Severity::Warning, &context(), 1_000, false, true)
            .await
            .unwrap();
        persistence
            .acknowledge(id, 1_500, Some("S-1-5-21-7".into()))
            .await
            .unwrap();
        persistence.snooze(id, Some(9_000)).await.unwrap();

        let record = persistence.record(id).unwrap().unwrap();
        assert_eq!(
            (
                record.acknowledged_at_unix_ms,
                record.acknowledged_by.as_deref(),
                record.snoozed_until_unix_ms
            ),
            (Some(1_500), Some("S-1-5-21-7"), Some(9_000))
        );
        assert_eq!(
            persistence.snoozes(8_999).unwrap(),
            vec![(context().dedup_key, 9_000)]
        );
        assert!(persistence.snoozes(9_000).unwrap().is_empty());
        assert_eq!(
            persistence.open_alerts().unwrap(),
            vec![OpenAlert {
                alert_id: id,
                rule_id: "r1".into(),
                dedup_key: context().dedup_key,
                details: BTreeMap::new(),
                acknowledged: true,
                clear_quietly: false,
            }]
        );

        persistence
            .audit_suppression(
                "acknowledge",
                &record,
                1_500,
                serde_json::json!({ "alert_id": id }),
            )
            .await
            .unwrap();
        assert!(persistence.actions_log(all()).unwrap().is_empty());
        let audits = temp
            .store
            .alerts()
            .query_actions(Some("r1"), Some("acknowledge"), StoreBridge::rows(all()))
            .unwrap();
        assert_eq!(audits.len(), 1);
    }

    #[tokio::test]
    async fn audited_actions_read_back_with_rule_id_and_outcome() {
        let temp = TempStore::open().await;
        let persistence = StoreAlertsPersistence::new(temp.store.alerts());
        let desktop = Action::Notify {
            channel_id: "desktop".into(),
        };
        let failed = ActionOutcome::Failed {
            reason: "webhook 500".into(),
        };
        for (rule_id, outcome, ms) in [
            (Some("r1"), ActionOutcome::Succeeded, 1_000),
            (None, failed.clone(), 2_000),
        ] {
            persistence
                .log_action(AuditedAction {
                    rule_id: rule_id.map(str::to_string),
                    app_identity_id: None,
                    action: desktop.clone(),
                    outcome,
                    dispatched_unix_ms: ms,
                })
                .await
                .expect("log action");
        }
        temp.store
            .writer()
            .submit(|tx| {
                tx.execute(
                    "INSERT INTO actions_log (action_kind, fired_at_unix_ms, context_json) VALUES ('notify', 3000, ?1)",
                    [r#"{"rule_id":"legacy","action":{"Notify":{"channel_id":"hook"}},"outcome":{"Failed":{"reason":"timeout"}}}"#],
                )?;
                Ok(())
            })
            .await
            .expect("packed legacy row");

        let entries: Vec<_> = persistence
            .actions_log(all())
            .unwrap()
            .into_iter()
            .map(|entry| {
                (
                    entry.rule_id,
                    entry.action,
                    entry.outcome,
                    entry.dispatched_unix_ms,
                )
            })
            .collect();
        assert_eq!(
            entries,
            vec![
                (
                    Some("legacy".into()),
                    Action::Notify {
                        channel_id: "hook".into()
                    },
                    ActionOutcome::Failed {
                        reason: "timeout".into()
                    },
                    3_000
                ),
                (None, desktop.clone(), failed, 2_000),
                (Some("r1".into()), desktop, ActionOutcome::Succeeded, 1_000),
            ]
        );
        let rule_ids: Vec<Option<String>> = temp
            .store
            .alerts()
            .query_actions(Some("r1"), None, StoreBridge::rows(all()))
            .unwrap()
            .into_iter()
            .map(|row| row.record.rule_id)
            .collect();
        assert_eq!(
            rule_ids,
            vec![Some("r1".into())],
            "rule_id is a real column"
        );
    }
}
