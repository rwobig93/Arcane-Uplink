//! `events` repository: the machine-wide event log plus per-user read state.
//!
//! Read state is keyed by an opaque `user_key` chosen by the caller. A user
//! has a watermark (`event_read_marks`: every event with `id <= up_to_id` is
//! read) and single reads above it (`event_reads`). An event is unread for a
//! user when its criticality tracks read state ([`EventCriticality::Event`]
//! or higher), its id is above the user's watermark, and the user has no
//! single read for it.

use std::cell::Cell;
use std::collections::BTreeSet;

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::query::TimeRange;
use crate::writer::StoreWriter;

/// Stored criticality. The discriminant is the `events.criticality` value;
/// the SQL below compares against `Event` (1) as the lowest level that
/// tracks read state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EventCriticality {
    Log = 0,
    Event = 1,
    Notify = 2,
    Alert = 3,
}

impl EventCriticality {
    pub fn as_i64(self) -> i64 {
        self as i64
    }

    fn from_column(idx: usize, value: i64) -> rusqlite::Result<Self> {
        match value {
            0 => Ok(EventCriticality::Log),
            1 => Ok(EventCriticality::Event),
            2 => Ok(EventCriticality::Notify),
            3 => Ok(EventCriticality::Alert),
            other => Err(rusqlite::Error::IntegralValueOutOfRange(idx, other)),
        }
    }
}

/// An event to record. `kind` and `source_ref` are opaque to the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    pub ts_unix_ms: i64,
    pub kind: String,
    pub criticality: EventCriticality,
    pub title: String,
    pub summary: String,
    pub details: Option<String>,
    pub source_ref: Option<String>,
    pub dedup_key: Option<String>,
    /// `(key, value)` pairs, stored as a JSON array.
    pub fields: Vec<(String, String)>,
    pub path: Option<String>,
}

/// JSON shape of one stored field.
#[derive(Serialize, Deserialize)]
struct StoredField {
    key: String,
    value: String,
}

/// A stored event with `read` resolved for one user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    pub id: i64,
    pub ts_unix_ms: i64,
    pub kind: String,
    pub criticality: EventCriticality,
    pub title: String,
    pub summary: String,
    pub details: Option<String>,
    pub source_ref: Option<String>,
    pub dedup_key: Option<String>,
    pub read: bool,
    pub fields: Vec<(String, String)>,
    pub path: Option<String>,
}

/// [`EventsRepo::list`] filter. Empty `kinds` means every kind.
#[derive(Debug, Clone)]
pub struct EventFilter {
    pub range: TimeRange,
    pub limit: u32,
    pub kinds: Vec<String>,
    pub min_criticality: Option<EventCriticality>,
    pub unread_only: bool,
    /// Keyset paging: only rows with a smaller id.
    pub before_id: Option<i64>,
}

impl EventFilter {
    /// Every event in `range`, newest first, at most `limit` rows.
    pub fn new(range: TimeRange, limit: u32) -> Self {
        Self {
            range,
            limit,
            kinds: Vec::new(),
            min_criticality: None,
            unread_only: false,
            before_id: None,
        }
    }
}

/// Rows removed by one [`EventsRepo::prune`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EventsPruneStats {
    pub aged_out: usize,
    pub over_cap: usize,
    pub orphaned_reads: usize,
}

/// Finds one recorded row by the kind, time and dedup key it was written
/// with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLocator {
    pub kind: String,
    pub ts_unix_ms: i64,
    pub dedup_key: String,
}

/// Turns the rows of two events that were really one change into one row.
/// Either row may be missing (never recorded, or pruned since).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPairRewrite {
    /// Rewritten into `replacement` when found, so its id and read state
    /// survive.
    pub kept: Option<EventLocator>,
    /// Deleted, or rewritten in place of a missing `kept` row.
    pub dropped: Option<EventLocator>,
    /// The surviving row's new content; `None` deletes both rows.
    pub replacement: Option<NewEvent>,
}

/// Rows changed by [`EventPairRewrite`]s.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EventRewriteStats {
    pub rewritten: usize,
    pub deleted: usize,
}

impl std::ops::AddAssign for EventRewriteStats {
    fn add_assign(&mut self, other: Self) {
        self.rewritten += other.rewritten;
        self.deleted += other.deleted;
    }
}

const EVENT_COLUMNS: &str =
    "e.id, e.ts_unix_ms, e.kind, e.criticality, e.title, e.summary, e.details, e.source_ref, e.dedup_key, e.fields, e.path";

/// Column index of the computed `read` value that follows [`EVENT_COLUMNS`].
const READ_COLUMN: usize = 11;

/// SQL for "the user bound to `?1` has a single read for `e`".
const HAS_SINGLE_READ: &str =
    "EXISTS (SELECT 1 FROM event_reads r WHERE r.user_key = ?1 AND r.event_id = e.id)";

#[derive(Clone)]
pub struct EventsRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl EventsRepo {
    /// Records `event` and returns its id.
    pub async fn insert(&self, event: NewEvent) -> Result<i64, StoreError> {
        self.writer
            .submit_returning(move |tx| Self::insert_row(tx, &event))
            .await
    }

    /// Records `event` unless an event with the same `dedup_key` was recorded
    /// at or after `event.ts_unix_ms - window_ms`; returns the new id, or
    /// `None` when suppressed. Events without a key are always recorded. The
    /// check and insert run in one write, so concurrent repeats cannot both
    /// pass.
    pub async fn insert_deduped(
        &self,
        event: NewEvent,
        window_ms: i64,
    ) -> Result<Option<i64>, StoreError> {
        Ok(self
            .insert_many_deduped(vec![event], window_ms)
            .await?
            .pop()
            .flatten())
    }

    /// [`Self::insert_deduped`] for several events in one write, in order;
    /// an event also counts as a repeat of an earlier one in the same call.
    /// Returns one entry per input.
    pub async fn insert_many_deduped(
        &self,
        events: Vec<NewEvent>,
        window_ms: i64,
    ) -> Result<Vec<Option<i64>>, StoreError> {
        if events.is_empty() {
            return Ok(Vec::new());
        }
        self.writer
            .submit_rows_returning(events.len(), move |tx| {
                let mut out = Vec::with_capacity(events.len());
                for event in &events {
                    if let Some(key) = &event.dedup_key {
                        // Bounded on both sides: a row stored while the clock
                        // was ahead must not hide the ones after it.
                        let window_ms = window_ms.max(0);
                        let since = event.ts_unix_ms.saturating_sub(window_ms);
                        let until = event.ts_unix_ms.saturating_add(window_ms);
                        let recent: bool = tx.query_row(
                            "SELECT EXISTS (SELECT 1 FROM events
                                            WHERE dedup_key = ?1 AND ts_unix_ms BETWEEN ?2 AND ?3)",
                            params![key, since, until],
                            |row| row.get(0),
                        )?;
                        if recent {
                            out.push(None);
                            continue;
                        }
                    }
                    out.push(Some(Self::insert_row(tx, event)?));
                }
                Ok(out)
            })
            .await
    }

    fn insert_row(tx: &Transaction<'_>, event: &NewEvent) -> rusqlite::Result<i64> {
        tx.execute(
            "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary, details, source_ref, dedup_key, fields, path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                event.ts_unix_ms,
                event.kind,
                event.criticality.as_i64(),
                event.title,
                event.summary,
                event.details,
                event.source_ref,
                event.dedup_key,
                Self::encode_fields(&event.fields),
                event.path
            ],
        )?;
        Ok(tx.last_insert_rowid())
    }

    /// `None` for no fields so plain events keep a NULL column.
    fn encode_fields(fields: &[(String, String)]) -> Option<String> {
        if fields.is_empty() {
            return None;
        }
        let stored: Vec<StoredField> = fields
            .iter()
            .map(|(key, value)| StoredField {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        serde_json::to_string(&stored).ok()
    }

    /// One event with `read` resolved for `user_key`.
    pub fn get(&self, user_key: &str, id: i64) -> Result<Option<EventRow>, StoreError> {
        let conn = self.pool.get()?;
        let watermark = Self::watermark_on(&conn, user_key)?;
        let bad_fields = Cell::new(false);
        let row = conn
            .query_row(
                &format!(
                    "SELECT {EVENT_COLUMNS}, (e.criticality < 1 OR e.id <= ?2 OR {HAS_SINGLE_READ})
                     FROM events e WHERE e.id = ?3"
                ),
                params![user_key, watermark, id],
                |row| Self::from_row(row, &bad_fields),
            )
            .optional()?;
        Self::warn_bad_fields(&bad_fields);
        Ok(row)
    }

    fn warn_bad_fields(bad_fields: &Cell<bool>) {
        if bad_fields.get() {
            tracing::warn!("event rows with unreadable detail fields were read as having none");
        }
    }

    /// Events matching `filter`, newest (highest id) first, with `read`
    /// resolved for `user_key`.
    pub fn list(&self, user_key: &str, filter: &EventFilter) -> Result<Vec<EventRow>, StoreError> {
        let conn = self.pool.get()?;
        let watermark = Self::watermark_on(&conn, user_key)?;
        let mut args: Vec<Value> = vec![
            Value::Text(user_key.to_string()),
            Value::Integer(watermark),
            Value::Integer(filter.range.start_unix_ms()),
            Value::Integer(filter.range.end_unix_ms()),
        ];
        let mut sql = format!(
            "SELECT {EVENT_COLUMNS}, (e.criticality < 1 OR e.id <= ?2 OR {HAS_SINGLE_READ}) AS read
             FROM events e
             WHERE e.ts_unix_ms >= ?3 AND e.ts_unix_ms < ?4"
        );
        if let Some(before_id) = filter.before_id {
            args.push(Value::Integer(before_id));
            sql.push_str(&format!(" AND e.id < ?{}", args.len()));
        }
        if let Some(min) = filter.min_criticality {
            args.push(Value::Integer(min.as_i64()));
            sql.push_str(&format!(" AND e.criticality >= ?{}", args.len()));
        }
        if !filter.kinds.is_empty() {
            let mut placeholders = Vec::with_capacity(filter.kinds.len());
            for kind in &filter.kinds {
                args.push(Value::Text(kind.clone()));
                placeholders.push(format!("?{}", args.len()));
            }
            sql.push_str(&format!(" AND e.kind IN ({})", placeholders.join(", ")));
        }
        if filter.unread_only {
            sql.push_str(&format!(
                " AND e.criticality >= 1 AND e.id > ?2 AND NOT {HAS_SINGLE_READ}"
            ));
        }
        args.push(Value::Integer(i64::from(filter.limit)));
        sql.push_str(&format!(" ORDER BY e.id DESC LIMIT ?{}", args.len()));

        let bad_fields = Cell::new(false);
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(args), |row| {
                Self::from_row(row, &bad_fields)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Self::warn_bad_fields(&bad_fields);
        Ok(rows)
    }

    /// Events unread by `user_key`.
    pub fn unread_count(&self, user_key: &str) -> Result<u32, StoreError> {
        let conn = self.pool.get()?;
        let watermark = Self::watermark_on(&conn, user_key)?;
        let count: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM events e
                 WHERE e.criticality >= 1 AND e.id > ?2 AND NOT {HAS_SINGLE_READ}"
            ),
            params![user_key, watermark],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// The highest event id recorded so far (0 when there are none).
    pub fn max_id(&self) -> Result<i64, StoreError> {
        let conn = self.pool.get()?;
        let id: Option<i64> = conn.query_row("SELECT MAX(id) FROM events", [], |row| row.get(0))?;
        Ok(id.unwrap_or(0))
    }

    /// `user_key`'s watermark, or `None` before [`Self::ensure_user`].
    pub fn watermark(&self, user_key: &str) -> Result<Option<i64>, StoreError> {
        let conn = self.pool.get()?;
        conn.query_row(
            "SELECT up_to_id FROM event_read_marks WHERE user_key = ?1",
            params![user_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    fn watermark_on(conn: &rusqlite::Connection, user_key: &str) -> Result<i64, StoreError> {
        let watermark: Option<i64> = conn
            .query_row(
                "SELECT up_to_id FROM event_read_marks WHERE user_key = ?1",
                params![user_key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(watermark.unwrap_or(0))
    }

    /// On first contact, starts `user_key`'s watermark at the newest event so
    /// a new account begins with nothing unread. Returns `true` when the user
    /// was new. Known users cost one read and no write.
    pub async fn ensure_user(&self, user_key: &str, now_unix_ms: i64) -> Result<bool, StoreError> {
        if self.watermark(user_key)?.is_some() {
            return Ok(false);
        }
        let user_key = user_key.to_string();
        let created = self
            .writer
            .submit_returning(move |tx| {
                tx.execute(
                    "INSERT OR IGNORE INTO event_read_marks (user_key, up_to_id, updated_unix_ms)
                     VALUES (?1, (SELECT COALESCE(MAX(id), 0) FROM events), ?2)",
                    params![user_key, now_unix_ms],
                )
            })
            .await?;
        Ok(created > 0)
    }

    /// Marks `ids` read for `user_key` and returns how many changed from
    /// unread to read. Ids that do not exist, are `Log` rows or are already
    /// read are skipped.
    pub async fn mark_read(
        &self,
        user_key: &str,
        ids: Vec<i64>,
        now_unix_ms: i64,
    ) -> Result<usize, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let user_key = user_key.to_string();
        self.writer
            .submit_rows_returning(ids.len(), move |tx| {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR IGNORE INTO event_reads (user_key, event_id, read_at_unix_ms)
                     SELECT ?1, e.id, ?3 FROM events e
                     WHERE e.id = ?2 AND e.criticality >= 1
                       AND e.id > COALESCE((SELECT up_to_id FROM event_read_marks WHERE user_key = ?1), 0)",
                )?;
                let mut total = 0;
                for id in ids {
                    total += stmt.execute(params![user_key, id, now_unix_ms])?;
                }
                Ok(total)
            })
            .await
    }

    /// Marks `ids` unread for `user_key` and returns how many changed from
    /// read to unread. Ids that do not exist, are `Log` rows or are already
    /// unread are skipped.
    ///
    /// An id above the watermark loses its single read. An id at or below it
    /// lowers the watermark to just below the lowest such id, and every other
    /// event the watermark stops covering gets a single read, so only the
    /// given ids change state. A user with no watermark row reads as
    /// watermark 0: only single reads are removed and no row is created, so
    /// [`Self::ensure_user`] still sees a first contact.
    pub async fn mark_unread(
        &self,
        user_key: &str,
        ids: Vec<i64>,
        now_unix_ms: i64,
    ) -> Result<usize, StoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let user_key = user_key.to_string();
        self.writer
            .submit_rows_returning(ids.len(), move |tx| {
                let watermark: Option<i64> = tx
                    .query_row(
                        "SELECT up_to_id FROM event_read_marks WHERE user_key = ?1",
                        params![user_key],
                        |row| row.get(0),
                    )
                    .optional()?;
                let mut tracked = tx.prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM events WHERE id = ?1 AND criticality >= 1)",
                )?;
                let mut targets = BTreeSet::new();
                for id in ids {
                    if tracked.query_row(params![id], |row| row.get::<_, bool>(0))? {
                        targets.insert(id);
                    }
                }
                let (covered, above): (Vec<i64>, Vec<i64>) = targets
                    .into_iter()
                    .partition(|id| watermark.is_some_and(|mark| *id <= mark));

                let mut forget = tx.prepare_cached(
                    "DELETE FROM event_reads WHERE user_key = ?1 AND event_id = ?2",
                )?;
                let mut changed = 0;
                for id in above {
                    changed += forget.execute(params![user_key, id])?;
                }
                if let (Some(lowest), Some(old_mark)) = (covered.first(), watermark) {
                    let new_mark = lowest - 1;
                    tx.execute(
                        "INSERT OR IGNORE INTO event_reads (user_key, event_id, read_at_unix_ms)
                         SELECT ?1, e.id, ?4 FROM events e
                         WHERE e.criticality >= 1 AND e.id > ?2 AND e.id <= ?3",
                        params![user_key, new_mark, old_mark, now_unix_ms],
                    )?;
                    tx.execute(
                        "UPDATE event_read_marks SET up_to_id = ?2, updated_unix_ms = ?3
                         WHERE user_key = ?1",
                        params![user_key, new_mark, now_unix_ms],
                    )?;
                    // The range insert above also covered these; dropping
                    // their reads is what leaves them unread.
                    for id in &covered {
                        forget.execute(params![user_key, id])?;
                    }
                    changed += covered.len();
                }
                Ok(changed)
            })
            .await
    }

    /// Raises `user_key`'s watermark to `up_to_id` (capped at the newest
    /// recorded event, never lowered) and drops that user's single reads it
    /// now covers. Returns whether the watermark moved.
    pub async fn mark_all_read(
        &self,
        user_key: &str,
        up_to_id: i64,
        now_unix_ms: i64,
    ) -> Result<bool, StoreError> {
        let user_key = user_key.to_string();
        let moved = self
            .writer
            .submit_returning(move |tx| {
                let n = tx.execute(
                    "INSERT INTO event_read_marks (user_key, up_to_id, updated_unix_ms)
                     VALUES (?1, MIN(?2, (SELECT COALESCE(MAX(id), 0) FROM events)), ?3)
                     ON CONFLICT(user_key) DO UPDATE
                         SET up_to_id = excluded.up_to_id, updated_unix_ms = excluded.updated_unix_ms
                         WHERE excluded.up_to_id > event_read_marks.up_to_id",
                    params![user_key, up_to_id, now_unix_ms],
                )?;
                tx.execute(
                    "DELETE FROM event_reads WHERE user_key = ?1
                       AND event_id <= (SELECT up_to_id FROM event_read_marks WHERE user_key = ?1)",
                    params![user_key],
                )?;
                Ok(n)
            })
            .await?;
        Ok(moved > 0)
    }

    /// Deletes events recorded before `older_than_unix_ms`, then the oldest
    /// beyond the newest `max_rows`, then single reads whose event is gone.
    /// Watermarks are kept.
    pub async fn prune(
        &self,
        older_than_unix_ms: i64,
        max_rows: u64,
    ) -> Result<EventsPruneStats, StoreError> {
        let keep = i64::try_from(max_rows).unwrap_or(i64::MAX);
        self.writer
            .submit_returning(move |tx| {
                let aged_out = tx.execute(
                    "DELETE FROM events WHERE ts_unix_ms < ?1",
                    params![older_than_unix_ms],
                )?;
                let over_cap = tx.execute(
                    "DELETE FROM events WHERE id <=
                         (SELECT id FROM events ORDER BY id DESC LIMIT 1 OFFSET ?1)",
                    params![keep],
                )?;
                let orphaned_reads = tx.execute(
                    "DELETE FROM event_reads
                     WHERE NOT EXISTS (SELECT 1 FROM events e WHERE e.id = event_reads.event_id)",
                    [],
                )?;
                Ok(EventsPruneStats {
                    aged_out,
                    over_cap,
                    orphaned_reads,
                })
            })
            .await
    }

    /// Applies `rewrite` inside a caller's transaction. A deleted row's
    /// single reads go with it.
    pub(crate) fn rewrite_pair_in(
        tx: &Transaction<'_>,
        rewrite: &EventPairRewrite,
    ) -> rusqlite::Result<EventRewriteStats> {
        let kept = Self::locate_in(tx, rewrite.kept.as_ref())?;
        let dropped = Self::locate_in(tx, rewrite.dropped.as_ref())?;
        let mut stats = EventRewriteStats::default();
        let (survivor, doomed): (Option<i64>, Vec<i64>) = match (&rewrite.replacement, kept) {
            (Some(_), Some(kept)) => (Some(kept), dropped.into_iter().collect()),
            (Some(_), None) => (dropped, Vec::new()),
            (None, kept) => (None, kept.into_iter().chain(dropped).collect()),
        };
        if let (Some(id), Some(event)) = (survivor, &rewrite.replacement) {
            stats.rewritten += tx.execute(
                "UPDATE events SET ts_unix_ms = ?2, kind = ?3, criticality = ?4, title = ?5,
                     summary = ?6, details = ?7, source_ref = ?8, dedup_key = ?9, fields = ?10, path = ?11
                 WHERE id = ?1",
                params![
                    id,
                    event.ts_unix_ms,
                    event.kind,
                    event.criticality.as_i64(),
                    event.title,
                    event.summary,
                    event.details,
                    event.source_ref,
                    event.dedup_key,
                    Self::encode_fields(&event.fields),
                    event.path
                ],
            )?;
        }
        for id in doomed {
            stats.deleted += tx.execute("DELETE FROM events WHERE id = ?1", params![id])?;
            tx.execute("DELETE FROM event_reads WHERE event_id = ?1", params![id])?;
        }
        Ok(stats)
    }

    fn locate_in(
        tx: &Transaction<'_>,
        locator: Option<&EventLocator>,
    ) -> rusqlite::Result<Option<i64>> {
        let Some(locator) = locator else {
            return Ok(None);
        };
        tx.query_row(
            "SELECT id FROM events WHERE dedup_key = ?1 AND ts_unix_ms = ?2 AND kind = ?3
             ORDER BY id LIMIT 1",
            params![locator.dedup_key, locator.ts_unix_ms, locator.kind],
            |row| row.get(0),
        )
        .optional()
    }

    /// Maps one row; sets `bad_fields` when its `fields` JSON is unreadable
    /// (the row then reads with no fields) so the caller can warn once.
    fn from_row(row: &rusqlite::Row<'_>, bad_fields: &Cell<bool>) -> rusqlite::Result<EventRow> {
        let fields = match row.get::<_, Option<String>>(9)? {
            None => Vec::new(),
            Some(text) => match serde_json::from_str::<Vec<StoredField>>(&text) {
                Ok(stored) => stored
                    .into_iter()
                    .map(|field| (field.key, field.value))
                    .collect(),
                Err(_) => {
                    bad_fields.set(true);
                    Vec::new()
                }
            },
        };
        Ok(EventRow {
            id: row.get(0)?,
            ts_unix_ms: row.get(1)?,
            kind: row.get(2)?,
            criticality: EventCriticality::from_column(3, row.get(3)?)?,
            title: row.get(4)?,
            summary: row.get(5)?,
            details: row.get(6)?,
            source_ref: row.get(7)?,
            dedup_key: row.get(8)?,
            read: row.get(READ_COLUMN)?,
            fields,
            path: row.get(10)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;

    const ALICE: &str = "win:S-1-5-21-1-1001";
    const BOB: &str = "unix:1000";

    fn event(ts_unix_ms: i64, criticality: EventCriticality) -> NewEvent {
        NewEvent {
            ts_unix_ms,
            kind: "install_added".into(),
            criticality,
            title: "Installed".into(),
            summary: format!("event at {ts_unix_ms}"),
            details: None,
            source_ref: Some(r#"{"InstallPackage":{"key":"msi:abc"}}"#.into()),
            dedup_key: None,
            fields: Vec::new(),
            path: None,
        }
    }

    #[tokio::test]
    async fn fields_and_path_round_trip_and_bad_json_reads_as_empty() {
        let store = open_test_store().await;
        let repo = store.events();
        let mut detailed = event(1, EventCriticality::Event);
        detailed.fields = vec![
            ("exe_path".into(), "C:\\app.exe".into()),
            ("pid".into(), "42".into()),
        ];
        detailed.path = Some("C:\\Program Files\\App".into());
        let ids = insert_all(
            &repo,
            vec![detailed.clone(), event(2, EventCriticality::Event)],
        )
        .await;
        let corrupt = ids[1];
        repo.writer
            .submit(move |tx| {
                tx.execute(
                    "UPDATE events SET fields = 'not json' WHERE id = ?1",
                    [corrupt],
                )?;
                Ok(())
            })
            .await
            .expect("corrupt");

        let rows = repo.list(ALICE, &all()).expect("list");
        assert!(rows[0].fields.is_empty(), "unparsable JSON reads as empty");
        assert_eq!(rows[1].fields, detailed.fields);
        assert_eq!(rows[1].path, detailed.path);
        assert_eq!(
            repo.get(ALICE, ids[1]).expect("get").expect("row").fields,
            Vec::new()
        );
        assert_eq!(
            repo.get(ALICE, ids[0]).expect("get").expect("row").fields,
            detailed.fields
        );
    }

    fn all() -> EventFilter {
        EventFilter::new(TimeRange::from_unix_ms(0, i64::MAX), 100)
    }

    async fn insert_all(repo: &EventsRepo, events: Vec<NewEvent>) -> Vec<i64> {
        let mut ids = Vec::new();
        for event in events {
            ids.push(repo.insert(event).await.expect("insert"));
        }
        ids
    }

    #[tokio::test]
    async fn a_row_from_the_future_does_not_hide_later_events() {
        const WINDOW_MS: i64 = 600_000;
        let store = open_test_store().await;
        let repo = store.events();
        let keyed = |ts_unix_ms: i64| NewEvent {
            dedup_key: Some("k".into()),
            ..event(ts_unix_ms, EventCriticality::Event)
        };
        let now = 1_800_000_000_000;
        let mut recorded = Vec::new();
        for ts in [
            now + 10 * 365 * 86_400_000,
            now,
            now + 1,
            // Slightly out of order is still a repeat.
            now - WINDOW_MS,
            now - WINDOW_MS - 1,
        ] {
            let id = repo.insert_deduped(keyed(ts), WINDOW_MS).await;
            recorded.push(id.expect("insert").is_some());
        }
        assert_eq!(recorded, [true, true, false, false, true]);
        assert_eq!(repo.list(ALICE, &all()).expect("list").len(), 3);
    }

    #[tokio::test]
    async fn insert_and_list_round_trip_newest_first() {
        let store = open_test_store().await;
        let repo = store.events();
        let mut first = event(1_000, EventCriticality::Alert);
        first.details = Some("details".into());
        first.dedup_key = Some("k".into());
        let ids = insert_all(
            &repo,
            vec![first.clone(), event(2_000, EventCriticality::Log)],
        )
        .await;
        assert!(ids[0] < ids[1]);

        let rows = repo.list(ALICE, &all()).expect("list");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, ids[1]);
        assert_eq!(
            rows[1],
            EventRow {
                id: ids[0],
                ts_unix_ms: 1_000,
                kind: first.kind,
                criticality: EventCriticality::Alert,
                title: first.title,
                summary: first.summary,
                details: first.details,
                source_ref: first.source_ref,
                dedup_key: first.dedup_key,
                read: false,
                fields: first.fields,
                path: first.path,
            }
        );
        assert!(rows[0].read, "Log rows are always read");
        assert_eq!(repo.get(ALICE, ids[0]).expect("get"), Some(rows[1].clone()));
        assert_eq!(repo.max_id().expect("max id"), ids[1]);
    }

    #[tokio::test]
    async fn unread_count_ignores_log_rows_and_rows_the_user_read() {
        let store = open_test_store().await;
        let repo = store.events();
        assert!(repo.ensure_user(ALICE, 1).await.expect("ensure"));
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Log),
                event(2, EventCriticality::Event),
                event(3, EventCriticality::Alert),
                event(4, EventCriticality::Notify),
            ],
        )
        .await;
        assert_eq!(repo.unread_count(ALICE).expect("count"), 3);
        assert_eq!(
            repo.get(ALICE, ids[3])
                .expect("get")
                .map(|row| row.criticality),
            Some(EventCriticality::Notify)
        );

        assert_eq!(
            repo.mark_read(ALICE, vec![ids[0], ids[1], 9_999], 10)
                .await
                .expect("mark"),
            1,
            "only the Event row changes; the Log row and a missing id are skipped"
        );
        assert_eq!(
            repo.mark_read(ALICE, vec![ids[1]], 11)
                .await
                .expect("again"),
            0
        );
        assert_eq!(repo.unread_count(ALICE).expect("count"), 2);

        let mut unread = all();
        unread.unread_only = true;
        let rows: Vec<_> = repo
            .list(ALICE, &unread)
            .expect("list")
            .into_iter()
            .map(|row| (row.id, row.read))
            .collect();
        assert_eq!(rows, vec![(ids[3], false), (ids[2], false)]);
    }

    #[tokio::test]
    async fn two_users_have_independent_read_state() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 1).await.expect("alice");
        repo.ensure_user(BOB, 1).await.expect("bob");
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Event),
            ],
        )
        .await;

        repo.mark_read(ALICE, vec![ids[0]], 5).await.expect("mark");
        assert_eq!(repo.unread_count(ALICE).expect("alice"), 1);
        assert_eq!(repo.unread_count(BOB).expect("bob"), 2);

        repo.mark_all_read(BOB, ids[1], 6).await.expect("all");
        assert_eq!(repo.unread_count(BOB).expect("bob"), 0);
        assert_eq!(repo.unread_count(ALICE).expect("alice"), 1);
        let alice_rows: Vec<_> = repo
            .list(ALICE, &all())
            .expect("list")
            .into_iter()
            .map(|row| row.read)
            .collect();
        assert_eq!(alice_rows, vec![false, true]);
    }

    #[tokio::test]
    async fn mark_all_read_leaves_newer_rows_unread_and_never_lowers() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 1).await.expect("ensure");
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Event),
            ],
        )
        .await;
        repo.mark_read(ALICE, vec![ids[1]], 3)
            .await
            .expect("single");

        let clicked_at = ids[0];
        let later = repo
            .insert(event(3, EventCriticality::Event))
            .await
            .expect("appended after the click");
        assert!(repo.mark_all_read(ALICE, clicked_at, 4).await.expect("all"));
        assert_eq!(repo.watermark(ALICE).expect("wm"), Some(clicked_at));
        assert_eq!(
            repo.unread_count(ALICE).expect("count"),
            1,
            "the event appended after the click stays unread"
        );
        let unread: Vec<_> = repo
            .list(ALICE, &all())
            .expect("list")
            .into_iter()
            .filter(|row| !row.read)
            .map(|row| row.id)
            .collect();
        assert_eq!(unread, vec![later]);

        assert!(!repo.mark_all_read(ALICE, 0, 5).await.expect("lower"));
        assert_eq!(repo.watermark(ALICE).expect("wm"), Some(clicked_at));

        assert!(repo.mark_all_read(ALICE, later, 6).await.expect("raise"));
        let reads: i64 = store
            .reader_for_test()
            .query_row(
                "SELECT COUNT(*) FROM event_reads WHERE user_key = ?1",
                [ALICE],
                |row| row.get(0),
            )
            .expect("reads");
        assert_eq!(reads, 0, "single reads under the watermark are dropped");
    }

    fn unread_ids(repo: &EventsRepo, user_key: &str) -> Vec<i64> {
        repo.list(user_key, &all())
            .expect("list")
            .into_iter()
            .filter(|row| !row.read)
            .map(|row| row.id)
            .collect()
    }

    fn single_reads(store: &crate::Store, user_key: &str) -> Vec<i64> {
        let conn = store.reader_for_test();
        let mut stmt = conn
            .prepare("SELECT event_id FROM event_reads WHERE user_key = ?1 ORDER BY event_id")
            .expect("prepare");
        stmt.query_map([user_key], |row| row.get(0))
            .expect("query")
            .collect::<rusqlite::Result<Vec<i64>>>()
            .expect("reads")
    }

    #[tokio::test]
    async fn mark_unread_above_the_watermark_drops_the_single_read() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 1).await.expect("ensure");
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Notify),
            ],
        )
        .await;
        repo.mark_read(ALICE, ids.clone(), 3).await.expect("read");
        assert_eq!(repo.unread_count(ALICE).expect("count"), 0);
        let mark = repo.watermark(ALICE).expect("wm");

        assert_eq!(
            repo.mark_unread(ALICE, vec![ids[1], ids[1]], 4)
                .await
                .expect("unread"),
            1
        );
        assert_eq!(unread_ids(&repo, ALICE), vec![ids[1]]);
        assert_eq!(repo.unread_count(ALICE).expect("count"), 1);
        assert_eq!(repo.watermark(ALICE).expect("wm"), mark, "watermark kept");
        assert_eq!(
            repo.mark_unread(ALICE, vec![ids[1]], 5)
                .await
                .expect("again"),
            0,
            "already unread"
        );
    }

    #[tokio::test]
    async fn mark_unread_below_the_watermark_keeps_neighbours_read() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 1).await.expect("ensure");
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Log),
                event(3, EventCriticality::Alert),
                event(4, EventCriticality::Event),
                event(5, EventCriticality::Notify),
            ],
        )
        .await;
        repo.mark_all_read(ALICE, ids[4], 6).await.expect("all");
        assert_eq!(repo.unread_count(ALICE).expect("count"), 0);

        assert_eq!(
            repo.mark_unread(ALICE, vec![ids[2]], 7)
                .await
                .expect("unread"),
            1
        );
        assert_eq!(repo.unread_count(ALICE).expect("count"), 1);
        assert_eq!(unread_ids(&repo, ALICE), vec![ids[2]]);
        assert_eq!(repo.watermark(ALICE).expect("wm"), Some(ids[2] - 1));
        assert!(
            repo.get(ALICE, ids[1]).expect("get").expect("row").read,
            "Log rows stay read"
        );
        assert_eq!(
            single_reads(&store, ALICE),
            vec![ids[3], ids[4]],
            "only tracked events the watermark stopped covering get a single read"
        );

        assert_eq!(
            repo.mark_unread(ALICE, vec![ids[0], ids[4]], 8)
                .await
                .expect("more"),
            2
        );
        assert_eq!(unread_ids(&repo, ALICE), vec![ids[4], ids[2], ids[0]]);
        assert_eq!(repo.watermark(ALICE).expect("wm"), Some(ids[0] - 1));

        let later = repo
            .insert(event(9, EventCriticality::Event))
            .await
            .expect("appended");
        assert_eq!(repo.unread_count(ALICE).expect("count"), 4);

        assert!(repo.mark_all_read(ALICE, later, 10).await.expect("all"));
        assert_eq!(repo.unread_count(ALICE).expect("count"), 0);
        assert!(single_reads(&store, ALICE).is_empty());
    }

    #[tokio::test]
    async fn mark_unread_ignores_log_rows_and_missing_ids() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 1).await.expect("ensure");
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Log),
            ],
        )
        .await;
        repo.mark_all_read(ALICE, ids[1], 3).await.expect("all");

        assert_eq!(
            repo.mark_unread(ALICE, vec![ids[1], 9_999, -1], 4)
                .await
                .expect("unread"),
            0
        );
        assert_eq!(repo.watermark(ALICE).expect("wm"), Some(ids[1]));
        assert_eq!(repo.unread_count(ALICE).expect("count"), 0);
        assert!(single_reads(&store, ALICE).is_empty());
        assert_eq!(
            repo.mark_unread(ALICE, Vec::new(), 5).await.expect("none"),
            0
        );
    }

    #[tokio::test]
    async fn mark_unread_changes_only_the_calling_user() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 1).await.expect("alice");
        repo.ensure_user(BOB, 1).await.expect("bob");
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Event),
                event(3, EventCriticality::Event),
            ],
        )
        .await;
        repo.mark_all_read(ALICE, ids[1], 4).await.expect("alice");
        repo.mark_all_read(BOB, ids[1], 4).await.expect("bob");
        repo.mark_read(ALICE, vec![ids[2]], 4).await.expect("alice");
        repo.mark_read(BOB, vec![ids[2]], 4).await.expect("bob");

        assert_eq!(
            repo.mark_unread(ALICE, vec![ids[0], ids[2]], 5)
                .await
                .expect("unread"),
            2
        );
        assert_eq!(unread_ids(&repo, ALICE), vec![ids[2], ids[0]]);
        assert_eq!(repo.unread_count(BOB).expect("bob"), 0);
        assert_eq!(repo.watermark(BOB).expect("wm"), Some(ids[1]));
        assert_eq!(single_reads(&store, BOB), vec![ids[2]]);
    }

    #[tokio::test]
    async fn mark_unread_without_a_watermark_only_drops_single_reads() {
        let store = open_test_store().await;
        let repo = store.events();
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Event),
            ],
        )
        .await;
        repo.mark_read(BOB, ids.clone(), 3).await.expect("read");

        assert_eq!(
            repo.mark_unread(BOB, vec![ids[0]], 4)
                .await
                .expect("unread"),
            1
        );
        assert_eq!(unread_ids(&repo, BOB), vec![ids[0]]);
        assert_eq!(repo.watermark(BOB).expect("wm"), None, "no row is created");
        assert!(
            repo.ensure_user(BOB, 5).await.expect("ensure"),
            "still a first contact"
        );
    }

    #[tokio::test]
    async fn prune_removes_the_single_reads_mark_unread_added() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 0).await.expect("ensure");
        let ids = insert_all(
            &repo,
            (1..=4)
                .map(|ts| event(ts * 1_000, EventCriticality::Event))
                .collect(),
        )
        .await;
        repo.mark_all_read(ALICE, ids[3], 1).await.expect("all");
        repo.mark_unread(ALICE, vec![ids[0]], 2)
            .await
            .expect("unread");
        assert_eq!(single_reads(&store, ALICE), ids[1..].to_vec());

        let stats = repo.prune(3_000, 50_000).await.expect("prune");
        assert_eq!(stats.aged_out, 2);
        assert_eq!(stats.orphaned_reads, 1);
        assert_eq!(single_reads(&store, ALICE), ids[2..].to_vec());
        assert_eq!(repo.unread_count(ALICE).expect("count"), 0);
    }

    #[tokio::test]
    async fn mark_all_read_is_capped_at_the_newest_event() {
        let store = open_test_store().await;
        let repo = store.events();
        let id = repo
            .insert(event(1, EventCriticality::Event))
            .await
            .expect("insert");
        repo.mark_all_read(ALICE, i64::MAX, 2).await.expect("all");
        assert_eq!(repo.watermark(ALICE).expect("wm"), Some(id));
        repo.insert(event(3, EventCriticality::Event))
            .await
            .expect("later");
        assert_eq!(repo.unread_count(ALICE).expect("count"), 1);
    }

    #[tokio::test]
    async fn a_first_contact_user_starts_with_nothing_unread() {
        let store = open_test_store().await;
        let repo = store.events();
        insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Event),
                event(2, EventCriticality::Alert),
            ],
        )
        .await;
        assert!(repo.ensure_user(BOB, 3).await.expect("first contact"));
        assert_eq!(repo.unread_count(BOB).expect("count"), 0);
        assert!(!repo.ensure_user(BOB, 4).await.expect("known user"));

        repo.insert(event(5, EventCriticality::Event))
            .await
            .expect("new");
        assert_eq!(repo.unread_count(BOB).expect("count"), 1);
    }

    #[tokio::test]
    async fn list_filters_by_kind_criticality_and_before_id() {
        let store = open_test_store().await;
        let repo = store.events();
        let mut device = event(3, EventCriticality::Alert);
        device.kind = "device_added".into();
        let ids = insert_all(
            &repo,
            vec![
                event(1, EventCriticality::Log),
                event(2, EventCriticality::Event),
                device,
            ],
        )
        .await;
        let ids_of = |filter: &EventFilter| -> Vec<i64> {
            repo.list(ALICE, filter)
                .expect("list")
                .into_iter()
                .map(|row| row.id)
                .collect()
        };

        let mut filter = all();
        filter.kinds = vec!["install_added".into()];
        assert_eq!(ids_of(&filter), vec![ids[1], ids[0]]);
        filter.min_criticality = Some(EventCriticality::Event);
        assert_eq!(ids_of(&filter), vec![ids[1]]);

        let mut filter = all();
        filter.min_criticality = Some(EventCriticality::Notify);
        assert_eq!(ids_of(&filter), vec![ids[2]]);

        let mut filter = all();
        filter.before_id = Some(ids[2]);
        filter.limit = 1;
        assert_eq!(ids_of(&filter), vec![ids[1]]);

        let filter = EventFilter::new(TimeRange::from_unix_ms(2, 3), 10);
        assert_eq!(ids_of(&filter), vec![ids[1]]);
    }

    #[tokio::test]
    async fn insert_deduped_suppresses_repeats_inside_the_window() {
        let store = open_test_store().await;
        let repo = store.events();
        let keyed = |ts| NewEvent {
            dedup_key: Some("net:app-1".into()),
            ..event(ts, EventCriticality::Event)
        };
        assert!(repo
            .insert_deduped(keyed(1_000), 600)
            .await
            .expect("first")
            .is_some());
        assert_eq!(
            repo.insert_deduped(keyed(1_500), 600)
                .await
                .expect("repeat"),
            None
        );
        assert!(repo
            .insert_deduped(keyed(1_700), 600)
            .await
            .expect("after the window")
            .is_some());
        assert!(repo
            .insert_deduped(event(1_700, EventCriticality::Event), 600)
            .await
            .expect("unkeyed")
            .is_some());
        assert_eq!(repo.list(ALICE, &all()).expect("list").len(), 3);
    }

    #[tokio::test]
    async fn insert_many_deduped_also_dedups_within_the_call() {
        let store = open_test_store().await;
        let repo = store.events();
        let keyed = |ts| NewEvent {
            dedup_key: Some("install:k:1".into()),
            ..event(ts, EventCriticality::Event)
        };
        let ids = repo
            .insert_many_deduped(
                vec![keyed(1), event(2, EventCriticality::Log), keyed(3)],
                600,
            )
            .await
            .expect("batch");
        assert!(ids[0].is_some() && ids[1].is_some());
        assert!(ids[0] < ids[1]);
        assert_eq!(ids[2], None);
        assert!(repo
            .insert_many_deduped(Vec::new(), 600)
            .await
            .expect("empty")
            .is_empty());
    }

    #[tokio::test]
    async fn prune_honours_age_and_cap_and_removes_orphaned_reads() {
        let store = open_test_store().await;
        let repo = store.events();
        repo.ensure_user(ALICE, 0).await.expect("ensure");
        let ids = insert_all(
            &repo,
            (1..=6)
                .map(|ts| event(ts * 1_000, EventCriticality::Event))
                .collect(),
        )
        .await;
        repo.mark_read(ALICE, ids.clone(), 1).await.expect("mark");
        repo.mark_all_read(BOB, ids[1], 1).await.expect("bob");

        let stats = repo.prune(2_000, 3).await.expect("prune");
        assert_eq!(
            stats,
            EventsPruneStats {
                aged_out: 1,
                over_cap: 2,
                orphaned_reads: 3,
            }
        );
        let left: Vec<_> = repo
            .list(ALICE, &all())
            .expect("list")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(left, vec![ids[5], ids[4], ids[3]]);
        let reads: i64 = store
            .reader_for_test()
            .query_row("SELECT COUNT(*) FROM event_reads", [], |row| row.get(0))
            .expect("reads");
        assert_eq!(reads, 3);
        assert_eq!(
            repo.watermark(BOB).expect("wm"),
            Some(ids[1]),
            "watermarks survive pruning"
        );

        assert_eq!(
            repo.prune(0, 50_000).await.expect("no-op"),
            EventsPruneStats::default()
        );
    }

    #[tokio::test]
    async fn ids_are_not_reused_after_everything_is_pruned() {
        let store = open_test_store().await;
        let repo = store.events();
        let old = repo
            .insert(event(1, EventCriticality::Event))
            .await
            .expect("old");
        repo.mark_all_read(ALICE, old, 2).await.expect("all");
        repo.prune(i64::MAX, 50_000).await.expect("prune all");

        let new = repo
            .insert(event(3, EventCriticality::Event))
            .await
            .expect("new");
        assert!(new > old);
        assert_eq!(repo.unread_count(ALICE).expect("count"), 1);
    }
}
