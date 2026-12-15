//! `probe_runs` / `hops` repository: scheduled reachability runs with their
//! ping summary and per-hop path statistics.
//!
//! Column vs JSON split (see migration 0003): time range, target, reached
//! flag, failure kind, loss, every RTT/jitter float and hop ttl/address/ASN
//! are columns; protocol, port, mode, resolved address, sent/received
//! counts, failure message and hop rDNS/AS name/country are `details_json`.
//! Protocol, mode and failure kind are caller-chosen labels.
//!
//! Migration 0006 adds `hops.last_rtt_ms` as a column (same tier as the
//! other RTT/jitter columns) and hop enrichment's lat/lon/city into the
//! existing `details_json` blob alongside rDNS/AS name/country - no new
//! column, since they are rendered, not filtered/sorted/charted.

use std::net::IpAddr;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::lttb::lttb;
use crate::pool::ReaderPool;
use crate::query::{Point, RowQuery, TimeRange};
use crate::repos::ColumnCodec;
use crate::writer::StoreWriter;

/// Ping series summary for one run.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PingSummaryRow {
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub rtt_min_ms: Option<f64>,
    pub rtt_avg_ms: Option<f64>,
    pub rtt_max_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
}

/// ASN/GeoIP/rDNS context for a hop. `lat`/`lon`/`city` are `None` for the
/// same addresses `asn`/`country` are: never looked up (private/bogon) or
/// no database - never `0.0`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HopEnrichmentRow {
    pub rdns: Option<String>,
    pub asn: Option<u32>,
    pub as_name: Option<String>,
    pub country: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub city: Option<String>,
}

/// Statistics for one TTL of a path trace.
#[derive(Debug, Clone, PartialEq)]
pub struct HopRow {
    pub ttl: u8,
    pub address: Option<IpAddr>,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub rtt_min_ms: Option<f64>,
    pub rtt_avg_ms: Option<f64>,
    pub rtt_max_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    /// The mtr-style "Last" RTT - the most recent answered probe at this
    /// TTL, distinct from the rolling min/avg/max. `None` when unanswered.
    pub last_rtt_ms: Option<f64>,
    pub enrichment: Option<HopEnrichmentRow>,
}

/// Why a run failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeFailureRow {
    pub kind: String,
    pub message: String,
}

/// One completed probe run with its hops.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeRunRow {
    pub target_id: String,
    pub started_unix_ms: i64,
    pub finished_unix_ms: i64,
    pub resolved_address: Option<IpAddr>,
    /// Protocol label, e.g. `icmp`/`tcp`/`udp`.
    pub protocol: String,
    /// Destination port for port-based protocols.
    pub port: Option<u16>,
    /// Probe mode label, e.g. `privileged`/`degraded`.
    pub mode: String,
    pub ping: PingSummaryRow,
    /// Empty when no trace ran this cycle.
    pub hops: Vec<HopRow>,
    pub destination_reached: bool,
    pub failure: Option<ProbeFailureRow>,
}

/// One emitted reachability event. `kind` is a caller-chosen label and
/// `event_json` the caller-encoded event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachabilityEventRow {
    pub target_id: String,
    pub ts_unix_ms: i64,
    pub kind: String,
    pub summary: String,
    pub event_json: String,
}

/// The stored explanation of one incident, keyed by the same
/// `(target_id, kind, ts_unix_ms)` triple as its [`ReachabilityEventRow`].
/// `kind` and `basis` are caller-chosen labels and `analysis_json` the
/// caller-encoded analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeAnalysisRow {
    pub target_id: String,
    pub kind: String,
    pub ts_unix_ms: i64,
    pub cause_ttl: u8,
    pub cause_address: Option<IpAddr>,
    pub cause_asn: Option<u32>,
    pub basis: String,
    pub analysis_json: String,
}

/// Which hop a blame history is about: by address when the hop answered,
/// otherwise by position on one target's path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlameFilter {
    Address(IpAddr),
    TargetHop { target_id: String, ttl: u8 },
}

/// One past incident that blamed a hop, with the incident summary when the
/// event row still exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameRow {
    pub target_id: String,
    pub kind: String,
    pub ts_unix_ms: i64,
    pub cause_ttl: u8,
    pub cause_address: Option<IpAddr>,
    pub basis: String,
    pub summary: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct RunDetails {
    resolved_address: Option<IpAddr>,
    protocol: String,
    port: Option<u16>,
    mode: String,
    sent: u32,
    received: u32,
    failure_message: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct HopDetails {
    sent: u32,
    received: u32,
    enrichment: Option<EnrichmentDetails>,
}

#[derive(Serialize, Deserialize)]
struct EnrichmentDetails {
    rdns: Option<String>,
    as_name: Option<String>,
    country: Option<String>,
    #[serde(default)]
    lat: Option<f64>,
    #[serde(default)]
    lon: Option<f64>,
    #[serde(default)]
    city: Option<String>,
}

/// Rows deleted per writer submission by the prune methods. A run cascades
/// to about ten hop rows, so this is smaller than other tables' chunks.
const PRUNE_BATCH_ROWS: i64 = 2000;

#[derive(Clone)]
pub struct ProbesRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl ProbesRepo {
    /// Records a run and its hops atomically, returning the new `probe_runs.id`.
    pub async fn record_run(&self, run: ProbeRunRow) -> Result<i64, StoreError> {
        let run_json = serde_json::to_string(&RunDetails {
            resolved_address: run.resolved_address,
            protocol: run.protocol.clone(),
            port: run.port,
            mode: run.mode.clone(),
            sent: run.ping.sent,
            received: run.ping.received,
            failure_message: run.failure.as_ref().map(|f| f.message.clone()),
        })?;
        let hop_json = run
            .hops
            .iter()
            .map(|hop| {
                serde_json::to_string(&HopDetails {
                    sent: hop.sent,
                    received: hop.received,
                    enrichment: hop.enrichment.as_ref().map(|e| EnrichmentDetails {
                        rdns: e.rdns.clone(),
                        as_name: e.as_name.clone(),
                        country: e.country.clone(),
                        lat: e.lat,
                        lon: e.lon,
                        city: e.city.clone(),
                    }),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        self.writer
            .submit_returning(move |tx| {
                tx.execute(
                    "INSERT INTO probe_runs
                        (target_id, started_unix_ms, finished_unix_ms, latency_ms, success, error_kind, details_json,
                         loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        run.target_id,
                        run.started_unix_ms,
                        run.finished_unix_ms,
                        run.ping.rtt_avg_ms,
                        run.destination_reached,
                        run.failure.as_ref().map(|f| f.kind.as_str()),
                        run_json,
                        run.ping.loss_pct,
                        run.ping.rtt_min_ms,
                        run.ping.rtt_max_ms,
                        run.ping.jitter_ms,
                    ],
                )?;
                let probe_run_id = tx.last_insert_rowid();
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO hops
                        (probe_run_id, hop_index, address, rtt_ms, reachability, details_json,
                         loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms, asn, last_rtt_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                for (hop, details_json) in run.hops.iter().zip(&hop_json) {
                    stmt.execute(params![
                        probe_run_id,
                        hop.ttl,
                        hop.address.map(|ip| ip.to_string()),
                        hop.rtt_avg_ms,
                        if hop.received > 0 { "reachable" } else { "timeout" },
                        details_json,
                        hop.loss_pct,
                        hop.rtt_min_ms,
                        hop.rtt_max_ms,
                        hop.jitter_ms,
                        hop.enrichment.as_ref().and_then(|e| e.asn),
                        hop.last_rtt_ms,
                    ])?;
                }
                Ok(probe_run_id)
            })
            .await
    }

    /// Lists runs (with hops) for `target_id` in `query`'s range newest first; runs written before migration 0003 are skipped.
    pub fn query_runs(
        &self,
        target_id: &str,
        query: RowQuery,
    ) -> Result<Vec<ProbeRunRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut run_stmt = conn.prepare(
            "SELECT id, target_id, started_unix_ms, finished_unix_ms, latency_ms, success, error_kind, details_json,
                    loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms
             FROM probe_runs
             WHERE target_id = ?1 AND started_unix_ms >= ?2 AND started_unix_ms < ?3
               AND loss_pct IS NOT NULL AND details_json IS NOT NULL
             ORDER BY started_unix_ms DESC, id DESC LIMIT ?4",
        )?;
        let mut hop_stmt = conn.prepare(
            "SELECT hop_index, address, rtt_ms, loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms, asn, details_json, last_rtt_ms
             FROM hops WHERE probe_run_id = ?1 ORDER BY hop_index, id",
        )?;

        let runs = run_stmt
            .query_map(
                params![
                    target_id,
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    query.limit
                ],
                |row| {
                    let details: RunDetails = ColumnCodec::json(7, &row.get::<_, String>(7)?)?;
                    let failure = row
                        .get::<_, Option<String>>(6)?
                        .map(|kind| ProbeFailureRow {
                            kind,
                            message: details.failure_message.clone().unwrap_or_default(),
                        });
                    let run = ProbeRunRow {
                        target_id: row.get(1)?,
                        started_unix_ms: row.get(2)?,
                        finished_unix_ms: row.get(3)?,
                        resolved_address: details.resolved_address,
                        protocol: details.protocol,
                        port: details.port,
                        mode: details.mode,
                        ping: PingSummaryRow {
                            sent: details.sent,
                            received: details.received,
                            loss_pct: row.get(8)?,
                            rtt_min_ms: row.get(9)?,
                            rtt_avg_ms: row.get(4)?,
                            rtt_max_ms: row.get(10)?,
                            jitter_ms: row.get(11)?,
                        },
                        hops: Vec::new(),
                        destination_reached: row.get(5)?,
                        failure,
                    };
                    Ok((row.get::<_, i64>(0)?, run))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        runs.into_iter()
            .map(|(id, mut run)| {
                run.hops = hop_stmt
                    .query_map(params![id], Self::hop_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(run)
            })
            .collect()
    }

    /// Destination average RTT (ms) for `target_id` over `range`, LTTB-downsampled; runs without an RTT are omitted.
    ///
    /// A range holding far more runs than `max_points` is first reduced inside
    /// SQLite to each time bucket's minimum and maximum (plus the first and
    /// last run), so only a few multiples of `max_points` rows reach LTTB.
    pub fn latency_history(
        &self,
        target_id: &str,
        range: TimeRange,
        max_points: usize,
    ) -> Result<Vec<Point>, StoreError> {
        let conn = self.pool.get()?;
        let (start, end) = (range.start_unix_ms(), range.end_unix_ms());
        let bucket_target = max_points.saturating_mul(Self::HISTORY_BUCKETS_PER_POINT);
        // Counts runs without an RTT too: the index alone answers it, and an
        // overcount only sends a range to the bucketed path a little early.
        let runs: i64 = conn.query_row(
            "SELECT COUNT(*) FROM probe_runs WHERE target_id = ?1 AND started_unix_ms >= ?2 AND started_unix_ms < ?3",
            params![target_id, start, end],
            |row| row.get(0),
        )?;
        if max_points < 3 || usize::try_from(runs).map_or(true, |runs| runs <= bucket_target) {
            return Ok(lttb(&Self::raw_latency(&conn, target_id, start, end)?, max_points));
        }
        let (Some(first), Some(last)) = (
            Self::edge_latency(&conn, target_id, start, end, "ASC")?,
            Self::edge_latency(&conn, target_id, start, end, "DESC")?,
        ) else {
            return Ok(Vec::new());
        };
        let width = (last.ts_unix_ms - first.ts_unix_ms) / bucket_target as i64 + 1;
        // A bucket's lowest and highest RTT are placed at its first and last
        // run: positioned within one bucket width, which is far below a pixel.
        let mut stmt = conn.prepare_cached(
            "SELECT MIN(started_unix_ms), MAX(started_unix_ms), MIN(latency_ms), MAX(latency_ms)
             FROM probe_runs
             WHERE target_id = ?1 AND started_unix_ms >= ?2 AND started_unix_ms < ?3 AND latency_ms IS NOT NULL",
        )?;
        let mut points = vec![first, last];
        points.reserve(bucket_target * 2);
        let mut bucket_start = first.ts_unix_ms;
        while bucket_start <= last.ts_unix_ms {
            let bucket_end = bucket_start.saturating_add(width);
            let bucket: (Option<i64>, Option<i64>, Option<f64>, Option<f64>) =
                stmt.query_row(params![target_id, bucket_start, bucket_end], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?;
            if let (Some(first_ts), Some(last_ts), Some(low), Some(high)) = bucket {
                points.push(Point {
                    ts_unix_ms: first_ts,
                    value: low,
                });
                points.push(Point {
                    ts_unix_ms: last_ts,
                    value: high,
                });
            }
            bucket_start = bucket_end;
        }
        points.sort_by(|a, b| {
            a.ts_unix_ms
                .cmp(&b.ts_unix_ms)
                .then(a.value.total_cmp(&b.value))
        });
        points.dedup();
        Ok(lttb(&points, max_points))
    }

    /// The oldest (`ASC`) or newest (`DESC`) run in the range that has an RTT.
    fn edge_latency(
        conn: &rusqlite::Connection,
        target_id: &str,
        start: i64,
        end: i64,
        order: &str,
    ) -> Result<Option<Point>, StoreError> {
        let point = conn
            .query_row(
                &format!(
                    "SELECT started_unix_ms, latency_ms FROM probe_runs
                     WHERE target_id = ?1 AND started_unix_ms >= ?2 AND started_unix_ms < ?3 AND latency_ms IS NOT NULL
                     ORDER BY started_unix_ms {order}, id {order} LIMIT 1"
                ),
                params![target_id, start, end],
                |row| {
                    Ok(Point {
                        ts_unix_ms: row.get(0)?,
                        value: row.get(1)?,
                    })
                },
            )
            .optional()?;
        Ok(point)
    }

    /// Candidate points LTTB receives per requested point when SQL reduces a range.
    const HISTORY_BUCKETS_PER_POINT: usize = 4;

    fn raw_latency(
        conn: &rusqlite::Connection,
        target_id: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<Point>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT started_unix_ms, latency_ms FROM probe_runs
             WHERE target_id = ?1 AND started_unix_ms >= ?2 AND started_unix_ms < ?3 AND latency_ms IS NOT NULL
             ORDER BY started_unix_ms ASC, id ASC",
        )?;
        let points = stmt
            .query_map(params![target_id, start, end], |row| {
                Ok(Point {
                    ts_unix_ms: row.get(0)?,
                    value: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(points)
    }

    pub async fn record_event(&self, event: ReachabilityEventRow) -> Result<(), StoreError> {
        self.writer
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO reachability_events (target_id, ts_unix_ms, kind, summary, event_json)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        event.target_id,
                        event.ts_unix_ms,
                        event.kind,
                        event.summary,
                        event.event_json
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Stores the explanation of one incident, replacing an earlier one for the same
    /// `(target_id, kind, ts_unix_ms)`.
    pub async fn record_analysis(&self, row: ProbeAnalysisRow) -> Result<(), StoreError> {
        self.writer
            .submit(move |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO reachability_incident_analysis
                         (target_id, kind, ts_unix_ms, cause_ttl, cause_address, cause_asn, basis, analysis_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        row.target_id,
                        row.kind,
                        row.ts_unix_ms,
                        row.cause_ttl,
                        row.cause_address.map(|ip| ip.to_string()),
                        row.cause_asn,
                        row.basis,
                        row.analysis_json
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// The stored explanation of one incident, `None` for incidents recorded without one.
    pub fn query_analysis(
        &self,
        target_id: &str,
        kind: &str,
        ts_unix_ms: i64,
    ) -> Result<Option<ProbeAnalysisRow>, StoreError> {
        let conn = self.pool.get()?;
        let row = conn
            .query_row(
                "SELECT target_id, kind, ts_unix_ms, cause_ttl, cause_address, cause_asn, basis, analysis_json
                 FROM reachability_incident_analysis
                 WHERE target_id = ?1 AND kind = ?2 AND ts_unix_ms = ?3",
                params![target_id, kind, ts_unix_ms],
                |row| {
                    Ok(ProbeAnalysisRow {
                        target_id: row.get(0)?,
                        kind: row.get(1)?,
                        ts_unix_ms: row.get(2)?,
                        cause_ttl: row.get(3)?,
                        cause_address: ColumnCodec::ip(4, row.get(4)?)?,
                        cause_asn: row.get(5)?,
                        basis: row.get(6)?,
                        analysis_json: row.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Incidents in `query`'s range that blamed the hop `filter` names, newest first.
    pub fn query_blame_history(
        &self,
        filter: &BlameFilter,
        query: RowQuery,
    ) -> Result<Vec<BlameRow>, StoreError> {
        let (address, target_id, ttl) = match filter {
            BlameFilter::Address(address) => (Some(address.to_string()), None, None),
            BlameFilter::TargetHop { target_id, ttl } => {
                (None, Some(target_id.as_str()), Some(*ttl))
            }
        };
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT a.target_id, a.kind, a.ts_unix_ms, a.cause_ttl, a.cause_address, a.basis,
                    (SELECT e.summary FROM reachability_events e
                     WHERE e.target_id = a.target_id AND e.kind = a.kind AND e.ts_unix_ms = a.ts_unix_ms
                     LIMIT 1)
             FROM reachability_incident_analysis a
             WHERE a.ts_unix_ms >= ?1 AND a.ts_unix_ms < ?2
               AND ((?3 IS NOT NULL AND a.cause_address = ?3)
                    OR (?3 IS NULL AND a.target_id = ?4 AND a.cause_ttl = ?5))
             ORDER BY a.ts_unix_ms DESC, a.id DESC LIMIT ?6",
        )?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    address,
                    target_id,
                    ttl,
                    query.limit
                ],
                |row| {
                    Ok(BlameRow {
                        target_id: row.get(0)?,
                        kind: row.get(1)?,
                        ts_unix_ms: row.get(2)?,
                        cause_ttl: row.get(3)?,
                        cause_address: ColumnCodec::ip(4, row.get(4)?)?,
                        basis: row.get(5)?,
                        summary: row.get(6)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Deletes `path_changed` rows older than `cutoff_unix_ms`; other event
    /// kinds are kept. Returns how many rows went.
    pub async fn prune_path_changes(&self, cutoff_unix_ms: i64) -> Result<u64, StoreError> {
        self.writer
            .submit_returning(move |tx| {
                let n = tx.execute(
                    "DELETE FROM reachability_events WHERE kind = 'path_changed' AND ts_unix_ms < ?1",
                    params![cutoff_unix_ms],
                )?;
                Ok(n as u64)
            })
            .await
    }

    /// Deletes runs that started before `cutoff_unix_ms`; their hops go with
    /// them through the foreign key cascade. Returns how many runs went.
    pub async fn prune_probe_runs(&self, cutoff_unix_ms: i64) -> Result<u64, StoreError> {
        self.prune_runs_in_batches(cutoff_unix_ms, PRUNE_BATCH_ROWS)
            .await
            .map(|(deleted, _)| deleted)
    }

    async fn prune_runs_in_batches(
        &self,
        cutoff_unix_ms: i64,
        batch_rows: i64,
    ) -> Result<(u64, u64), StoreError> {
        self.prune_in_batches(batch_rows, move |tx, limit| {
            tx.execute(
                "DELETE FROM probe_runs WHERE id IN (
                     SELECT id FROM probe_runs WHERE started_unix_ms < ?1
                     ORDER BY started_unix_ms LIMIT ?2)",
                params![cutoff_unix_ms, limit],
            )
        })
        .await
    }

    /// Deletes events older than `cutoff_unix_ms` except `path_changed`
    /// (see [`Self::prune_path_changes`]) and an `endpoint_down` with no
    /// later `endpoint_recovered` for its target, which is still open.
    /// Incident analysis follows the same rule. Returns how many event rows went.
    pub async fn prune_events(&self, cutoff_unix_ms: i64) -> Result<u64, StoreError> {
        // Analysis goes first: whether an outage is open is read from the events, which the
        // second step then deletes.
        self.prune_analysis_in_batches(cutoff_unix_ms, PRUNE_BATCH_ROWS)
            .await?;
        self.prune_events_in_batches(cutoff_unix_ms, PRUNE_BATCH_ROWS)
            .await
            .map(|(deleted, _)| deleted)
    }

    /// SQL for "this `endpoint_down` row of `table` has no later `endpoint_recovered`".
    fn unresolved_outage(table: &str) -> String {
        format!(
            "({table}.kind = 'endpoint_down' AND NOT EXISTS (
                 SELECT 1 FROM reachability_events r
                 WHERE r.target_id = {table}.target_id
                   AND r.kind = 'endpoint_recovered'
                   AND r.ts_unix_ms > {table}.ts_unix_ms))"
        )
    }

    async fn prune_analysis_in_batches(
        &self,
        cutoff_unix_ms: i64,
        batch_rows: i64,
    ) -> Result<(u64, u64), StoreError> {
        let table = "reachability_incident_analysis";
        let sql = format!(
            "DELETE FROM {table} WHERE id IN (
                 SELECT id FROM {table}
                 WHERE ts_unix_ms < ?1 AND NOT {}
                 ORDER BY ts_unix_ms LIMIT ?2)",
            Self::unresolved_outage(table)
        );
        self.prune_in_batches(batch_rows, move |tx, limit| {
            tx.execute(&sql, params![cutoff_unix_ms, limit])
        })
        .await
    }

    async fn prune_events_in_batches(
        &self,
        cutoff_unix_ms: i64,
        batch_rows: i64,
    ) -> Result<(u64, u64), StoreError> {
        let table = "reachability_events";
        let sql = format!(
            "DELETE FROM {table} WHERE id IN (
                 SELECT id FROM {table}
                 WHERE kind <> 'path_changed' AND ts_unix_ms < ?1
                   AND NOT {}
                 ORDER BY ts_unix_ms LIMIT ?2)",
            Self::unresolved_outage(table)
        );
        self.prune_in_batches(batch_rows, move |tx, limit| {
            tx.execute(&sql, params![cutoff_unix_ms, limit])
        })
        .await
    }

    /// Runs `delete` once per writer submission, each limited to
    /// `batch_rows` rows so the writer is never held for one long
    /// transaction, until a batch comes back short. Returns the rows deleted
    /// and the number of batches run.
    async fn prune_in_batches<F>(
        &self,
        batch_rows: i64,
        delete: F,
    ) -> Result<(u64, u64), StoreError>
    where
        F: Fn(&rusqlite::Transaction<'_>, i64) -> rusqlite::Result<usize> + Clone + Send + 'static,
    {
        let (mut deleted, mut batches) = (0u64, 0u64);
        loop {
            let step = delete.clone();
            let n = self
                .writer
                .submit_returning(move |tx| Ok(step(tx, batch_rows)? as u64))
                .await?;
            deleted += n;
            batches += 1;
            if n < batch_rows as u64 {
                return Ok((deleted, batches));
            }
            tokio::task::yield_now().await;
        }
    }

    /// Lists events in `query`'s range newest first, optionally for one target.
    pub fn query_events(
        &self,
        target_id: Option<&str>,
        query: RowQuery,
    ) -> Result<Vec<ReachabilityEventRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT target_id, ts_unix_ms, kind, summary, event_json FROM reachability_events
             WHERE ts_unix_ms >= ?1 AND ts_unix_ms < ?2 AND (?3 IS NULL OR target_id = ?3)
             ORDER BY ts_unix_ms DESC, id DESC LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    target_id,
                    query.limit
                ],
                |row| {
                    Ok(ReachabilityEventRow {
                        target_id: row.get(0)?,
                        ts_unix_ms: row.get(1)?,
                        kind: row.get(2)?,
                        summary: row.get(3)?,
                        event_json: row.get(4)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn hop_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HopRow> {
        let details: HopDetails = ColumnCodec::json(8, &row.get::<_, String>(8)?)?;
        let asn: Option<u32> = row.get(7)?;
        Ok(HopRow {
            ttl: row.get(0)?,
            address: ColumnCodec::ip(1, row.get(1)?)?,
            sent: details.sent,
            received: details.received,
            loss_pct: row.get(3)?,
            rtt_min_ms: row.get(4)?,
            rtt_avg_ms: row.get(2)?,
            rtt_max_ms: row.get(5)?,
            jitter_ms: row.get(6)?,
            last_rtt_ms: row.get(9)?,
            enrichment: details.enrichment.map(|e| HopEnrichmentRow {
                rdns: e.rdns,
                asn,
                as_name: e.as_name,
                country: e.country,
                lat: e.lat,
                lon: e.lon,
                city: e.city,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::test_support::open_test_store;

    fn full_run(started: i64) -> ProbeRunRow {
        ProbeRunRow {
            target_id: "t1".into(),
            started_unix_ms: started,
            finished_unix_ms: started + 1_234,
            resolved_address: Some(IpAddr::V6(Ipv6Addr::new(
                0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111,
            ))),
            protocol: "tcp".into(),
            port: Some(443),
            mode: "privileged".into(),
            ping: PingSummaryRow {
                sent: 10,
                received: 9,
                loss_pct: 10.000_000_000_000_002,
                rtt_min_ms: Some(0.1),
                rtt_avg_ms: Some(12.345_678_901_234_567),
                rtt_max_ms: Some(1e-300),
                jitter_ms: Some(0.333_333_333_333_333_3),
            },
            hops: vec![
                HopRow {
                    ttl: 1,
                    address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
                    sent: 3,
                    received: 3,
                    loss_pct: 0.0,
                    rtt_min_ms: Some(0.5),
                    rtt_avg_ms: Some(0.7),
                    rtt_max_ms: Some(0.9),
                    jitter_ms: Some(0.1),
                    last_rtt_ms: Some(0.6),
                    enrichment: Some(HopEnrichmentRow {
                        rdns: Some("gw.lan".into()),
                        asn: Some(4_200_000_000),
                        as_name: Some("Comcast".into()),
                        country: Some("US".into()),
                        lat: Some(37.7749),
                        lon: Some(-122.4194),
                        city: Some("San Francisco".into()),
                    }),
                },
                HopRow {
                    ttl: 2,
                    address: Some(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))),
                    sent: 3,
                    received: 1,
                    loss_pct: 66.666_666_666_666_67,
                    rtt_min_ms: Some(5.0),
                    rtt_avg_ms: Some(5.0),
                    rtt_max_ms: Some(5.0),
                    jitter_ms: None,
                    last_rtt_ms: Some(5.0),
                    enrichment: Some(HopEnrichmentRow::default()),
                },
                HopRow {
                    ttl: 255,
                    address: None,
                    sent: 3,
                    received: 0,
                    loss_pct: 100.0,
                    rtt_min_ms: None,
                    rtt_avg_ms: None,
                    rtt_max_ms: None,
                    jitter_ms: None,
                    last_rtt_ms: None,
                    enrichment: None,
                },
            ],
            destination_reached: true,
            failure: Some(ProbeFailureRow {
                kind: "timeout".into(),
                message: "partial loss".into(),
            }),
        }
    }

    fn sparse_run(started: i64) -> ProbeRunRow {
        ProbeRunRow {
            target_id: "t1".into(),
            started_unix_ms: started,
            finished_unix_ms: started,
            resolved_address: None,
            protocol: "icmp".into(),
            port: None,
            mode: "degraded".into(),
            ping: PingSummaryRow::default(),
            hops: Vec::new(),
            destination_reached: false,
            failure: None,
        }
    }

    fn all() -> RowQuery {
        RowQuery::new(TimeRange::from_unix_ms(i64::MIN, i64::MAX), 100)
    }

    #[tokio::test]
    async fn runs_round_trip_full_and_sparse_newest_first() {
        let store = open_test_store().await;
        let repo = store.probes();
        let full = full_run(2_000);
        let sparse = sparse_run(1_000);
        let other_target = ProbeRunRow {
            target_id: "t2".into(),
            ..full_run(3_000)
        };
        repo.record_run(sparse.clone()).await.expect("sparse");
        repo.record_run(full.clone()).await.expect("full");
        repo.record_run(other_target).await.expect("other");

        assert_eq!(
            repo.query_runs("t1", all()).expect("query"),
            vec![full.clone(), sparse]
        );
        let limited = RowQuery::new(TimeRange::from_unix_ms(0, 2_001), 1);
        assert_eq!(repo.query_runs("t1", limited).expect("limited"), vec![full]);
    }

    #[tokio::test]
    async fn events_survive_a_restart_newest_first_by_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        let event = |target: &str, ts: i64| ReachabilityEventRow {
            target_id: target.into(),
            ts_unix_ms: ts,
            kind: "endpoint_down".into(),
            summary: format!("{target} down at {ts}"),
            event_json: format!(r#"{{"ts":{ts}}}"#),
        };
        {
            let store = crate::test_support::open_test_store_at(&db_path).await;
            for row in [event("t1", 1_000), event("t2", 2_000), event("t1", 3_000)] {
                store.probes().record_event(row).await.expect("record");
            }
        }
        let store = crate::test_support::open_test_store_at(&db_path).await;
        let repo = store.probes();
        assert_eq!(
            repo.query_events(None, all()).expect("all"),
            vec![event("t1", 3_000), event("t2", 2_000), event("t1", 1_000)]
        );
        assert_eq!(
            repo.query_events(
                Some("t1"),
                RowQuery::new(TimeRange::from_unix_ms(0, 3_000), 10)
            )
            .expect("t1 window"),
            vec![event("t1", 1_000)]
        );
    }

    fn hop_count(store: &crate::Store) -> i64 {
        store
            .reader_for_test()
            .query_row("SELECT COUNT(*) FROM hops", [], |r| r.get(0))
            .expect("count hops")
    }

    #[tokio::test]
    async fn pruning_runs_removes_only_old_runs_and_their_hops_in_batches() {
        let store = open_test_store().await;
        let repo = store.probes();
        for target in ["t1", "t2"] {
            for started in [1_000, 2_000, 3_000, 9_000] {
                let run = ProbeRunRow {
                    target_id: target.into(),
                    ..full_run(started)
                };
                repo.record_run(run).await.expect("run");
            }
        }
        assert_eq!(hop_count(&store), 8 * 3);

        let (deleted, batches) = repo.prune_runs_in_batches(5_000, 2).await.expect("prune");
        assert_eq!(deleted, 6);
        assert_eq!(batches, 4, "three full batches and one empty one");
        assert_eq!(hop_count(&store), 2 * 3, "hops follow their runs");
        for target in ["t1", "t2"] {
            let left = repo.query_runs(target, all()).expect("query");
            assert_eq!(
                left.iter().map(|r| r.started_unix_ms).collect::<Vec<_>>(),
                vec![9_000]
            );
        }
        assert_eq!(repo.prune_probe_runs(5_000).await.expect("again"), 0);
    }

    #[tokio::test]
    async fn pruning_events_keeps_path_changes_and_unresolved_outages() {
        let store = open_test_store().await;
        let repo = store.probes();
        let event = |target: &str, ts: i64, kind: &str| ReachabilityEventRow {
            target_id: target.into(),
            ts_unix_ms: ts,
            kind: kind.into(),
            summary: "s".into(),
            event_json: "{}".into(),
        };
        for row in [
            event("t1", 100, "endpoint_down"),
            event("t1", 200, "endpoint_recovered"),
            event("t1", 300, "high_latency"),
            event("t1", 400, "path_changed"),
            event("t2", 150, "endpoint_down"),
            event("t2", 160, "packet_loss"),
            event("t1", 9_000, "high_latency"),
        ] {
            repo.record_event(row).await.expect("record");
        }

        let (deleted, batches) = repo.prune_events_in_batches(5_000, 2).await.expect("prune");
        assert_eq!(deleted, 4, "resolved outage, recovery, latency, loss");
        assert_eq!(batches, 3);
        let mut kept: Vec<_> = repo
            .query_events(None, all())
            .expect("query")
            .into_iter()
            .map(|r| (r.target_id, r.ts_unix_ms, r.kind))
            .collect();
        kept.sort();
        assert_eq!(
            kept,
            vec![
                ("t1".to_string(), 400, "path_changed".to_string()),
                ("t1".to_string(), 9_000, "high_latency".to_string()),
                ("t2".to_string(), 150, "endpoint_down".to_string()),
            ]
        );
    }

    fn analysis_row(
        target: &str,
        kind: &str,
        ts: i64,
        ttl: u8,
        address: Option<IpAddr>,
    ) -> ProbeAnalysisRow {
        ProbeAnalysisRow {
            target_id: target.into(),
            kind: kind.into(),
            ts_unix_ms: ts,
            cause_ttl: ttl,
            cause_address: address,
            cause_asn: Some(64_500),
            basis: "LastAnsweringHop".into(),
            analysis_json: format!(r#"{{"ts":{ts}}}"#),
        }
    }

    fn lan(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
    }

    #[tokio::test]
    async fn analysis_survives_a_restart_and_is_replaced_for_the_same_incident() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let store = crate::test_support::open_test_store_at(&db_path).await;
            let repo = store.probes();
            repo.record_analysis(analysis_row("t1", "endpoint_down", 1_000, 4, lan(4)))
                .await
                .expect("record");
            let mut updated = analysis_row("t1", "endpoint_down", 1_000, 5, lan(5));
            updated.analysis_json = "{\"v\":2}".into();
            repo.record_analysis(updated).await.expect("replace");
        }
        let store = crate::test_support::open_test_store_at(&db_path).await;
        let repo = store.probes();
        let stored = repo
            .query_analysis("t1", "endpoint_down", 1_000)
            .expect("query")
            .expect("row");
        assert_eq!((stored.cause_ttl, stored.cause_address), (5, lan(5)));
        assert_eq!(stored.analysis_json, "{\"v\":2}");
        assert_eq!(
            repo.query_analysis("t1", "hop_failure", 1_000)
                .expect("query"),
            None,
            "an incident without analysis has no row"
        );
    }

    #[tokio::test]
    async fn blame_history_follows_the_address_or_the_target_hop_newest_first() {
        let store = open_test_store().await;
        let repo = store.probes();
        repo.record_event(ReachabilityEventRow {
            target_id: "t1".into(),
            ts_unix_ms: 3_000,
            kind: "endpoint_down".into(),
            summary: "t1 went down".into(),
            event_json: "{}".into(),
        })
        .await
        .expect("event");
        for row in [
            analysis_row("t1", "endpoint_down", 1_000, 4, lan(4)),
            analysis_row("t2", "endpoint_down", 2_000, 6, lan(4)),
            analysis_row("t1", "endpoint_down", 3_000, 4, lan(4)),
            analysis_row("t1", "packet_loss", 4_000, 7, lan(7)),
            analysis_row("t1", "endpoint_down", 5_000, 3, None),
            analysis_row("t1", "hop_failure", 6_000, 3, None),
        ] {
            repo.record_analysis(row).await.expect("record");
        }

        let by_address = repo
            .query_blame_history(&BlameFilter::Address(lan(4).unwrap()), all())
            .expect("by address");
        let seen: Vec<_> = by_address
            .iter()
            .map(|r| (r.target_id.as_str(), r.ts_unix_ms))
            .collect();
        assert_eq!(seen, [("t1", 3_000), ("t2", 2_000), ("t1", 1_000)]);
        assert_eq!(by_address[0].summary.as_deref(), Some("t1 went down"));
        assert_eq!(by_address[1].summary, None, "the event row may be gone");

        let silent = repo
            .query_blame_history(
                &BlameFilter::TargetHop {
                    target_id: "t1".into(),
                    ttl: 3,
                },
                RowQuery::new(TimeRange::from_unix_ms(0, 10_000), 1),
            )
            .expect("by target hop");
        assert_eq!(silent.len(), 1, "limited");
        assert_eq!(silent[0].ts_unix_ms, 6_000);
    }

    #[tokio::test]
    async fn pruning_analysis_keeps_unresolved_outages_and_removes_old_rows() {
        let store = open_test_store().await;
        let repo = store.probes();
        let event = |target: &str, ts: i64, kind: &str| ReachabilityEventRow {
            target_id: target.into(),
            ts_unix_ms: ts,
            kind: kind.into(),
            summary: "s".into(),
            event_json: "{}".into(),
        };
        for row in [
            event("t1", 100, "endpoint_down"),
            event("t1", 200, "endpoint_recovered"),
            event("t2", 150, "endpoint_down"),
            event("t2", 160, "packet_loss"),
        ] {
            repo.record_event(row).await.expect("record");
        }
        for row in [
            analysis_row("t1", "endpoint_down", 100, 4, lan(4)),
            analysis_row("t2", "endpoint_down", 150, 4, lan(4)),
            analysis_row("t2", "packet_loss", 160, 4, lan(4)),
            analysis_row("t1", "packet_loss", 9_000, 4, lan(4)),
        ] {
            repo.record_analysis(row).await.expect("record");
        }

        repo.prune_events(5_000).await.expect("prune");

        let kept: Vec<_> = repo
            .query_blame_history(&BlameFilter::Address(lan(4).unwrap()), all())
            .expect("query")
            .into_iter()
            .map(|r| (r.target_id, r.ts_unix_ms))
            .collect();
        assert_eq!(kept, [("t1".to_string(), 9_000), ("t2".to_string(), 150)]);
        assert_eq!(
            repo.query_analysis("t1", "endpoint_down", 100).expect("q"),
            None,
            "a resolved outage's analysis is pruned with its event"
        );
    }

    #[tokio::test]
    async fn latency_history_uses_destination_rtt_and_skips_unknown_and_legacy_runs() {
        let store = open_test_store().await;
        let repo = store.probes();
        repo.record_run(full_run(1_000)).await.expect("run 1");
        repo.record_run(sparse_run(2_000)).await.expect("no rtt");
        let mut later = full_run(3_000);
        later.ping.rtt_avg_ms = Some(20.5);
        repo.record_run(later).await.expect("run 3");
        store
            .writer()
            .submit(|tx| {
                tx.execute(
                    "INSERT INTO probe_runs (target_id, started_unix_ms, latency_ms, success) VALUES ('t1', 4000, 7.5, 1)",
                    [],
                )?;
                Ok(())
            })
            .await
            .expect("legacy-shaped row");

        let points = repo
            .latency_history("t1", TimeRange::from_unix_ms(0, 10_000), 100)
            .expect("history");
        assert_eq!(
            points,
            vec![
                Point {
                    ts_unix_ms: 1_000,
                    value: 12.345_678_901_234_567
                },
                Point {
                    ts_unix_ms: 3_000,
                    value: 20.5
                },
                Point {
                    ts_unix_ms: 4_000,
                    value: 7.5
                },
            ]
        );
        assert_eq!(
            repo.query_runs("t1", all()).expect("runs").len(),
            3,
            "legacy rows lack details and are skipped by query_runs"
        );
    }

    /// Inserts `runs` one-second-apart runs for `t1`, with the RTT `rtt(i)`.
    async fn seed_runs(store: &crate::Store, runs: i64, rtt: impl Fn(i64) -> f64 + Send + 'static) {
        store
            .writer()
            .submit(move |tx| {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO probe_runs (target_id, started_unix_ms, latency_ms, success)
                     VALUES ('t1', ?1, ?2, 1)",
                )?;
                for i in 0..runs {
                    stmt.execute(params![1_000 + i * 1_000, rtt(i)])?;
                }
                Ok(())
            })
            .await
            .expect("seed runs");
    }

    #[tokio::test]
    async fn latency_history_over_many_runs_keeps_the_point_count_range_and_spikes() {
        let store = open_test_store().await;
        let repo = store.probes();
        let runs = 20_000;
        seed_runs(&store, runs, |i| if i == 12_345 { 900.0 } else { (i % 50) as f64 }).await;
        let range = TimeRange::from_unix_ms(0, i64::MAX);

        let bucketed = repo.latency_history("t1", range, 100).expect("bucketed");
        let conn = repo.pool.get().expect("conn");
        let raw = lttb(
            &ProbesRepo::raw_latency(&conn, "t1", 0, i64::MAX).expect("raw"),
            100,
        );
        assert_eq!(bucketed.len(), raw.len());
        assert_eq!(bucketed.len(), 100);
        assert_eq!(bucketed[0].ts_unix_ms, 1_000);
        assert_eq!(bucketed[99].ts_unix_ms, 1_000 + (runs - 1) * 1_000);
        assert!(bucketed.windows(2).all(|w| w[0].ts_unix_ms <= w[1].ts_unix_ms));
        assert!(
            bucketed.iter().any(|p| p.value == 900.0),
            "a one-run spike survives the reduction"
        );
    }

    #[tokio::test]
    async fn latency_history_at_or_below_the_bucket_threshold_is_the_raw_series() {
        let store = open_test_store().await;
        let repo = store.probes();
        seed_runs(&store, 400, |i| i as f64).await;
        let points = repo
            .latency_history("t1", TimeRange::from_unix_ms(0, i64::MAX), 100)
            .expect("history");
        assert_eq!(points.len(), 100);
        assert_eq!(points[0].value, 0.0);
        assert_eq!(points[99].value, 399.0);
        assert!(repo
            .latency_history("other", TimeRange::from_unix_ms(0, i64::MAX), 100)
            .expect("empty")
            .is_empty());
    }

    /// Run with `cargo test -p uplink-store --release -- --ignored --nocapture latency_history_timing`.
    #[tokio::test]
    #[ignore = "timing measurement"]
    async fn latency_history_timing_over_500k_runs() {
        let store = open_test_store().await;
        let repo = store.probes();
        seed_runs(&store, 500_000, |i| (i % 97) as f64).await;
        let range = TimeRange::from_unix_ms(0, i64::MAX);

        let started = std::time::Instant::now();
        let points = repo.latency_history("t1", range, 600).expect("bucketed");
        let bucketed = started.elapsed();
        let conn = repo.pool.get().expect("conn");
        let started = std::time::Instant::now();
        let raw = lttb(
            &ProbesRepo::raw_latency(&conn, "t1", 0, i64::MAX).expect("raw"),
            600,
        );
        let load_all = started.elapsed();
        println!(
            "latency_history 500k runs: SQL buckets {bucketed:?} ({} points), load all then LTTB {load_all:?} ({} points)",
            points.len(),
            raw.len()
        );
    }
}
