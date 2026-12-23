//! `network_flows_1m` repository: per-app, per-minute, per-remote-endpoint
//! network traffic aggregates.
//!
//! Byte counts are `None` when the collector could not count bytes
//! (degraded modes) - never `0`. Accumulating into an existing row sums the
//! known counts and only leaves the total `None` when every contribution
//! was unknown.
//!
//! Caveat: the table's `UNIQUE(app_identity_id, bucket_start_unix_ms,
//! remote_ip, remote_port, proto)` constraint follows standard SQL NULL
//! semantics (`NULL` never equals `NULL`), so repeated
//! [`NetworkRepo::accumulate`] calls only collapse into one row when
//! `remote_ip`/`remote_port` are the same *non-null* value for a bucket.
//!
//! Column vs JSON split for endpoint enrichment (migration 0006): country
//! code and ASN number are columns, city/ASN org/coordinates live in
//! [`EndpointEnrichmentRow`]'s JSON blob. Like `remote_host`, a later
//! `accumulate` call with unknown enrichment keeps the previously known
//! value rather than overwriting it with NULL.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use uplink_core::identity::{UNKNOWN_PROCESS_EXE, UNKNOWN_PROCESS_ID, UNKNOWN_PROCESS_NAME};

use crate::error::StoreError;
use crate::lttb::lttb;
use crate::pool::ReaderPool;
use crate::query::{Point, RowQuery, TimeRange};
use crate::repos::process_usage::BucketGrid;
use crate::repos::ColumnCodec;
use crate::writer::StoreWriter;

/// Width of one `network_flows_1m` bucket, used to turn byte totals into rates.
pub const FLOW_BUCKET_MS: i64 = 60_000;

/// Identity of one flow bucket row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowKey {
    pub app_identity_id: String,
    pub bucket_start_unix_ms: i64,
    /// Transport label, e.g. `tcp`/`udp`.
    pub proto: String,
    pub remote_ip: Option<IpAddr>,
    pub remote_port: Option<u16>,
}

/// GeoIP/ASN enrichment for a flow's remote endpoint (migration 0006).
/// `country_code` and `asn` are columns; `city`, `asn_org` and the
/// coordinates live in the row's JSON blob. Unknown fields are `None`,
/// never `0`/`0.0`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EndpointEnrichmentRow {
    pub country_code: Option<String>,
    pub asn: Option<u32>,
    pub asn_org: Option<String>,
    pub city: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

/// The JSON-blob half of [`EndpointEnrichmentRow`] (everything but the
/// column fields `country_code`/`asn`).
#[derive(Serialize, Deserialize)]
struct EnrichmentDetails {
    asn_org: Option<String>,
    city: Option<String>,
    lat: Option<f64>,
    lon: Option<f64>,
}

impl EndpointEnrichmentRow {
    /// Splits into the three stored columns: country code, ASN number and
    /// the JSON blob. `None` when the row carries no enrichment at all,
    /// rather than an empty-but-present blob.
    fn to_columns(row: Option<&Self>) -> (Option<&str>, Option<u32>, Option<String>) {
        match row {
            None => (None, None, None),
            Some(row) => {
                let details = EnrichmentDetails {
                    asn_org: row.asn_org.clone(),
                    city: row.city.clone(),
                    lat: row.lat,
                    lon: row.lon,
                };
                // Plain strings and numbers always serialise; `.ok()` only drops the blob
                // if that ever stopped being true.
                let json = serde_json::to_string(&details).ok();
                (row.country_code.as_deref(), row.asn, json)
            }
        }
    }

    /// Rebuilds a row from its three stored columns. `None` when every
    /// column was NULL (no enrichment ever recorded for this bucket).
    fn from_columns(
        idx: usize,
        country_code: Option<String>,
        asn: Option<u32>,
        json: Option<String>,
    ) -> rusqlite::Result<Option<Self>> {
        if country_code.is_none() && asn.is_none() && json.is_none() {
            return Ok(None);
        }
        let details = json
            .as_deref()
            .map(|text| ColumnCodec::json::<EnrichmentDetails>(idx, text))
            .transpose()?
            .unwrap_or(EnrichmentDetails {
                asn_org: None,
                city: None,
                lat: None,
                lon: None,
            });
        Ok(Some(Self {
            country_code,
            asn,
            asn_org: details.asn_org,
            city: details.city,
            lat: details.lat,
            lon: details.lon,
        }))
    }
}

/// One app in the per-range app list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppListRow {
    pub app_identity_id: String,
    pub display_name: String,
    pub exe_path: Option<String>,
    pub windows_service: Option<String>,
    pub systemd_unit: Option<String>,
}

impl AppListRow {
    /// Windows service, else the executable's file name, else the systemd
    /// unit, else the id. The shared unknown-process identity is labelled
    /// rather than shown as its placeholder path.
    fn display_name(
        id: &str,
        exe_path: Option<&str>,
        windows_service: Option<&str>,
        systemd_unit: Option<&str>,
    ) -> String {
        if id == UNKNOWN_PROCESS_ID {
            return UNKNOWN_PROCESS_NAME.to_string();
        }
        windows_service
            .filter(|s| !s.is_empty() && !s.contains(','))
            .or_else(|| {
                exe_path
                    .and_then(|p| p.rsplit(['/', '\\']).next())
                    .filter(|n| !n.is_empty())
            })
            .or(systemd_unit)
            .unwrap_or(id)
            .to_string()
    }
}

/// One flow bucket row.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowRow {
    pub key: FlowKey,
    pub remote_host: Option<String>,
    /// Where `remote_host` came from (caller label, e.g. `dns_observed`).
    pub remote_host_source: Option<String>,
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub connection_count: u64,
    pub enrichment: Option<EndpointEnrichmentRow>,
}

/// Downsampled send/receive rates in bytes per second.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrafficSeries {
    pub tx_bps: Vec<Point>,
    pub rx_bps: Vec<Point>,
}

/// One endpoint's traffic summed over a snapshot window. Unknown byte totals
/// stay `None`; `first_bucket_unix_ms`/`last_bucket_unix_ms` are bucket
/// starts.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotFlow {
    pub app: AppListRow,
    pub proto: String,
    pub remote_ip: IpAddr,
    pub remote_port: u16,
    pub remote_host: Option<String>,
    pub remote_host_source: Option<String>,
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub connection_count: u64,
    pub first_bucket_unix_ms: i64,
    pub last_bucket_unix_ms: i64,
    pub enrichment: Option<EndpointEnrichmentRow>,
}

/// The busiest endpoints in a window plus how many there were in all.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FlowSnapshot {
    pub flows: Vec<SnapshotFlow>,
    pub total_endpoints: u32,
}

/// One bucket of the activity series. Empty buckets have `entries` 0 and
/// unknown bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityRow {
    pub bucket_start_unix_ms: i64,
    pub bytes: Option<u64>,
    pub entries: u32,
}

/// One app's rates (bytes/s, sent plus received) across the buckets of an
/// [`AppTrafficSeries`]; `None` marks a bucket with no known byte counts.
#[derive(Debug, Clone, PartialEq)]
pub struct AppTrafficRow {
    pub app: AppListRow,
    pub values: Vec<Option<f64>>,
}

/// Bucketed top-N per-app traffic with the same shape as the per-app usage
/// series: every vector has one entry per bucket.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AppTrafficSeries {
    pub step_ms: i64,
    pub bucket_starts: Vec<i64>,
    pub apps: Vec<AppTrafficRow>,
    pub other: Vec<Option<f64>>,
    pub total: Vec<Option<f64>>,
}

/// Most buckets one [`NetworkRepo::activity`] call returns.
pub const MAX_ACTIVITY_BUCKETS: i64 = 10_000;

const PRUNE_BATCH_ROWS: i64 = 5000;

/// Endpoints with a known address and port only: a row without one cannot be
/// placed or told apart.
const SNAPSHOT_SQL: &str = "
    SELECT f.app_identity_id, f.remote_ip, f.remote_port, f.proto, f.host, f.host_source,
           f.sent, f.recv, f.conns, f.first_bucket, f.last_bucket, f.country, f.asn, f.enrichment,
           i.exe_path, i.windows_service, i.systemd_unit
    FROM (
        SELECT app_identity_id, remote_ip, remote_port, proto,
               MAX(remote_host) AS host, MAX(remote_host_source) AS host_source,
               SUM(bytes_sent) AS sent, SUM(bytes_recv) AS recv,
               SUM(connection_count) AS conns,
               MIN(bucket_start_unix_ms) AS first_bucket, MAX(bucket_start_unix_ms) AS last_bucket,
               MAX(remote_country_code) AS country, MAX(remote_asn) AS asn,
               MAX(remote_enrichment_json) AS enrichment,
               COALESCE(SUM(bytes_sent), 0) + COALESCE(SUM(bytes_recv), 0) AS total
        FROM network_flows_1m
        WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2
          AND (?3 IS NULL OR app_identity_id = ?3)
          AND remote_ip IS NOT NULL AND remote_port IS NOT NULL
        GROUP BY app_identity_id, remote_ip, remote_port, proto
        ORDER BY total DESC, conns DESC, app_identity_id, remote_ip, remote_port, proto
        LIMIT ?4
    ) f
    LEFT JOIN app_identity i ON i.id = f.app_identity_id
    ORDER BY f.total DESC, f.conns DESC, f.app_identity_id, f.remote_ip, f.remote_port, f.proto";

const SNAPSHOT_COUNT_SQL: &str = "
    SELECT COUNT(*) FROM (
        SELECT 1 FROM network_flows_1m
        WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2
          AND (?3 IS NULL OR app_identity_id = ?3)
          AND remote_ip IS NOT NULL AND remote_port IS NOT NULL
        GROUP BY app_identity_id, remote_ip, remote_port, proto)";

/// Slots are counted from the range start so a point always begins at the
/// requested start.
const ACTIVITY_SQL: &str = "
    SELECT (bucket_start_unix_ms - ?1) / ?3 AS slot, SUM(bytes_sent), SUM(bytes_recv),
           COUNT(DISTINCT app_identity_id || '|' || COALESCE(remote_ip, '') || '|' ||
                          COALESCE(remote_port, '') || '|' || proto)
    FROM network_flows_1m
    WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2
    GROUP BY slot ORDER BY slot";

/// Known byte counts per app and minute bucket; both `NULL` when nothing was
/// counted.
const TOP_APPS_SQL: &str = "
    SELECT bucket_start_unix_ms, app_identity_id, SUM(bytes_sent), SUM(bytes_recv)
    FROM network_flows_1m
    WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2
    GROUP BY bucket_start_unix_ms, app_identity_id";

#[derive(Clone)]
pub struct NetworkRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl NetworkRepo {
    /// Accumulates completed bucket rows in one batched write, creating rows on first sight.
    pub async fn accumulate(&self, rows: Vec<FlowRow>) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.writer
            .submit(move |tx| {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO network_flows_1m
                        (app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_host_source,
                         remote_port, proto, bytes_sent, bytes_recv, connection_count,
                         remote_country_code, remote_asn, remote_enrichment_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                     ON CONFLICT(app_identity_id, bucket_start_unix_ms, remote_ip, remote_port, proto) DO UPDATE SET
                        remote_host = COALESCE(excluded.remote_host, remote_host),
                        remote_host_source = COALESCE(excluded.remote_host_source, remote_host_source),
                        bytes_sent = CASE
                            WHEN excluded.bytes_sent IS NULL THEN bytes_sent
                            WHEN bytes_sent IS NULL THEN excluded.bytes_sent
                            ELSE bytes_sent + excluded.bytes_sent END,
                        bytes_recv = CASE
                            WHEN excluded.bytes_recv IS NULL THEN bytes_recv
                            WHEN bytes_recv IS NULL THEN excluded.bytes_recv
                            ELSE bytes_recv + excluded.bytes_recv END,
                        connection_count = connection_count + excluded.connection_count,
                        remote_country_code = COALESCE(excluded.remote_country_code, remote_country_code),
                        remote_asn = COALESCE(excluded.remote_asn, remote_asn),
                        remote_enrichment_json = COALESCE(excluded.remote_enrichment_json, remote_enrichment_json)",
                )?;
                for row in &rows {
                    let (country_code, asn, enrichment_json) =
                        EndpointEnrichmentRow::to_columns(row.enrichment.as_ref());
                    stmt.execute(params![
                        row.key.app_identity_id,
                        row.key.bucket_start_unix_ms,
                        row.key.remote_ip.map(|ip| ip.to_string()),
                        row.remote_host,
                        row.remote_host_source,
                        row.key.remote_port,
                        row.key.proto,
                        row.bytes_sent.map(|b| b as i64),
                        row.bytes_recv.map(|b| b as i64),
                        row.connection_count as i64,
                        country_code,
                        asn,
                        enrichment_json,
                    ])?;
                }
                Ok(())
            })
            .await
    }

    /// Lists bucket rows in `query`'s range newest first, across apps or for one app.
    pub fn query_flows(
        &self,
        query: RowQuery,
        app_identity_id: Option<&str>,
    ) -> Result<Vec<FlowRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT app_identity_id, bucket_start_unix_ms, proto, remote_ip, remote_port, remote_host,
                    remote_host_source, bytes_sent, bytes_recv, connection_count,
                    remote_country_code, remote_asn, remote_enrichment_json
             FROM network_flows_1m
             WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2 AND (?3 IS NULL OR app_identity_id = ?3)
             ORDER BY bucket_start_unix_ms DESC, id DESC LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(
                params![
                    query.range.start_unix_ms(),
                    query.range.end_unix_ms(),
                    app_identity_id,
                    query.limit
                ],
                |row| {
                    Ok(FlowRow {
                        key: FlowKey {
                            app_identity_id: row.get(0)?,
                            bucket_start_unix_ms: row.get(1)?,
                            proto: row.get(2)?,
                            remote_ip: ColumnCodec::ip(3, row.get(3)?)?,
                            remote_port: row.get(4)?,
                        },
                        remote_host: row.get(5)?,
                        remote_host_source: row.get(6)?,
                        bytes_sent: row.get::<_, Option<i64>>(7)?.map(|b| b as u64),
                        bytes_recv: row.get::<_, Option<i64>>(8)?.map(|b| b as u64),
                        connection_count: row.get::<_, i64>(9)? as u64,
                        enrichment: EndpointEnrichmentRow::from_columns(
                            12,
                            row.get(10)?,
                            row.get::<_, Option<i64>>(11)?.map(|n| n as u32),
                            row.get(12)?,
                        )?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Per-bucket send/receive rates (bytes/s), total or for one app, LTTB-downsampled; buckets with no known bytes are omitted.
    pub fn traffic_history(
        &self,
        app_identity_id: Option<&str>,
        range: TimeRange,
        max_points: usize,
    ) -> Result<TrafficSeries, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT bucket_start_unix_ms, SUM(bytes_sent), SUM(bytes_recv) FROM network_flows_1m
             WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2 AND (?3 IS NULL OR app_identity_id = ?3)
             GROUP BY bucket_start_unix_ms ORDER BY bucket_start_unix_ms ASC",
        )?;
        let mut tx = Vec::new();
        let mut rx = Vec::new();
        let mut rows = stmt.query(params![
            range.start_unix_ms(),
            range.end_unix_ms(),
            app_identity_id
        ])?;
        let rate = |bytes: i64| bytes as f64 * 1_000.0 / FLOW_BUCKET_MS as f64;
        while let Some(row) = rows.next()? {
            let ts_unix_ms: i64 = row.get(0)?;
            if let Some(sent) = row.get::<_, Option<i64>>(1)? {
                tx.push(Point {
                    ts_unix_ms,
                    value: rate(sent),
                });
            }
            if let Some(recv) = row.get::<_, Option<i64>>(2)? {
                rx.push(Point {
                    ts_unix_ms,
                    value: rate(recv),
                });
            }
        }
        Ok(TrafficSeries {
            tx_bps: lttb(&tx, max_points),
            rx_bps: lttb(&rx, max_points),
        })
    }

    /// The `limit` busiest endpoints (by bytes, then connections) over
    /// `range`, summed across its buckets, with the count of all endpoints in
    /// the range. Reads on the reader pool.
    pub fn snapshot_flows(&self, range: TimeRange, limit: u32) -> Result<FlowSnapshot, StoreError> {
        self.flow_table(range, None, limit)
    }

    /// [`Self::snapshot_flows`] restricted to one app when `app_identity_id`
    /// is set; the endpoint count covers the same filter.
    pub fn flow_table(
        &self,
        range: TimeRange,
        app_identity_id: Option<&str>,
        limit: u32,
    ) -> Result<FlowSnapshot, StoreError> {
        let conn = self.pool.get()?;
        let (start, end) = (range.start_unix_ms(), range.end_unix_ms());
        let total_endpoints: i64 = conn.query_row(
            SNAPSHOT_COUNT_SQL,
            params![start, end, app_identity_id],
            |row| row.get(0),
        )?;
        let mut stmt = conn.prepare_cached(SNAPSHOT_SQL)?;
        let flows = stmt
            .query_map(params![start, end, app_identity_id, limit], |row| {
                let id: String = row.get(0)?;
                let exe_path: Option<String> = row.get(14)?;
                let windows_service: Option<String> = row.get(15)?;
                let systemd_unit: Option<String> = row.get(16)?;
                let ip: Option<IpAddr> = ColumnCodec::ip(1, row.get(1)?)?;
                let port: Option<u16> = row.get(2)?;
                let (Some(remote_ip), Some(remote_port)) = (ip, port) else {
                    return Err(rusqlite::Error::InvalidColumnType(
                        1,
                        "remote_ip".into(),
                        rusqlite::types::Type::Null,
                    ));
                };
                Ok(SnapshotFlow {
                    app: AppListRow {
                        display_name: AppListRow::display_name(
                            &id,
                            exe_path.as_deref(),
                            windows_service.as_deref(),
                            systemd_unit.as_deref(),
                        ),
                        app_identity_id: id,
                        exe_path: exe_path.filter(|p| p != UNKNOWN_PROCESS_EXE),
                        windows_service,
                        systemd_unit,
                    },
                    proto: row.get(3)?,
                    remote_ip,
                    remote_port,
                    remote_host: row.get(4)?,
                    remote_host_source: row.get(5)?,
                    bytes_sent: row.get::<_, Option<i64>>(6)?.map(|b| b as u64),
                    bytes_recv: row.get::<_, Option<i64>>(7)?.map(|b| b as u64),
                    connection_count: row.get::<_, i64>(8)? as u64,
                    first_bucket_unix_ms: row.get(9)?,
                    last_bucket_unix_ms: row.get(10)?,
                    enrichment: EndpointEnrichmentRow::from_columns(
                        13,
                        row.get(11)?,
                        row.get::<_, Option<i64>>(12)?.map(|n| n as u32),
                        row.get(13)?,
                    )?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(FlowSnapshot {
            flows,
            total_endpoints: total_endpoints as u32,
        })
    }

    /// One point per `bucket_ms` slot from `range`'s start, empty slots
    /// included, at most [`MAX_ACTIVITY_BUCKETS`] of them. Bytes are sent plus
    /// received over the slot's known counts and `None` when none is known;
    /// `entries` counts distinct flows, so a wide slot does not count one flow
    /// once per minute. Reads on the reader pool.
    pub fn activity(
        &self,
        range: TimeRange,
        bucket_ms: i64,
    ) -> Result<Vec<ActivityRow>, StoreError> {
        let bucket_ms = bucket_ms.max(1);
        let start = range.start_unix_ms();
        let span = range.end_unix_ms().saturating_sub(start).max(0);
        let slots = (span / bucket_ms + i64::from(span % bucket_ms != 0)).min(MAX_ACTIVITY_BUCKETS);
        let end = start.saturating_add(slots * bucket_ms);
        let mut rows: Vec<ActivityRow> = (0..slots)
            .map(|slot| ActivityRow {
                bucket_start_unix_ms: start + slot * bucket_ms,
                bytes: None,
                entries: 0,
            })
            .collect();
        if rows.is_empty() {
            return Ok(rows);
        }
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare_cached(ACTIVITY_SQL)?;
        let mut found = stmt.query(params![start, end, bucket_ms])?;
        while let Some(row) = found.next()? {
            let slot: i64 = row.get(0)?;
            let sent: Option<i64> = row.get(1)?;
            let recv: Option<i64> = row.get(2)?;
            let Some(out) = usize::try_from(slot).ok().and_then(|s| rows.get_mut(s)) else {
                continue;
            };
            out.bytes = (sent.is_some() || recv.is_some())
                .then(|| (sent.unwrap_or(0) + recv.unwrap_or(0)) as u64);
            out.entries = row.get::<_, i64>(3)? as u32;
        }
        Ok(rows)
    }

    /// The `top` apps by sent plus received bytes over `range`, as rates in at
    /// most `max_buckets` buckets, plus what the rest moved and the total.
    /// A step bucket averages the minute buckets that have known counts, an
    /// app absent from one of them counting as 0; a step bucket without any
    /// known count is `None`, never 0. Reads on the reader pool.
    pub fn top_apps_history(
        &self,
        range: TimeRange,
        max_buckets: usize,
        top: usize,
    ) -> Result<AppTrafficSeries, StoreError> {
        let start = range.start_unix_ms();
        let end = range.end_unix_ms().max(start + 1);
        let (step, first) = BucketGrid::fit(start, end, FLOW_BUCKET_MS, max_buckets.max(1) as i64);
        let count = ((end - first + step - 1) / step).max(1) as usize;

        let conn = self.pool.get()?;
        let mut stmt = conn.prepare_cached(TOP_APPS_SQL)?;
        let rows = stmt
            .query_map(params![first, end], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut present: Vec<BTreeSet<i64>> = vec![BTreeSet::new(); count];
        let mut sums: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for (bucket, app, sent, recv) in rows {
            if sent.is_none() && recv.is_none() {
                continue;
            }
            let idx = ((bucket - first) / step) as usize;
            if idx >= count {
                continue;
            }
            present[idx].insert(bucket);
            let bytes = sent.unwrap_or(0) + recv.unwrap_or(0);
            sums.entry(app).or_insert_with(|| vec![0.0; count])[idx] += bytes as f64;
        }
        let rate = |bytes: f64, idx: usize| -> Option<f64> {
            let minutes = present[idx].len();
            (minutes > 0).then(|| bytes * 1_000.0 / (minutes as i64 * FLOW_BUCKET_MS) as f64)
        };

        let mut ranked: Vec<(&String, f64)> = sums
            .iter()
            .map(|(id, values)| (id, values.iter().sum::<f64>()))
            .filter(|(_, sum)| *sum > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        ranked.truncate(top);

        let total: Vec<Option<f64>> = (0..count)
            .map(|idx| rate(sums.values().map(|values| values[idx]).sum(), idx))
            .collect();
        let mut apps = Vec::with_capacity(ranked.len());
        let mut shown = vec![0.0; count];
        for (id, _) in &ranked {
            let values: Vec<Option<f64>> =
                (0..count).map(|idx| rate(sums[*id][idx], idx)).collect();
            for (idx, value) in values.iter().enumerate() {
                shown[idx] += value.unwrap_or(0.0);
            }
            apps.push(AppTrafficRow {
                app: Self::load_app(&conn, id)?,
                values,
            });
        }
        let other = total
            .iter()
            .zip(&shown)
            .map(|(total, shown)| total.map(|total| (total - shown).max(0.0)))
            .collect();

        Ok(AppTrafficSeries {
            step_ms: step,
            bucket_starts: (0..count as i64).map(|idx| first + idx * step).collect(),
            apps,
            other,
            total,
        })
    }

    fn load_app(conn: &rusqlite::Connection, id: &str) -> Result<AppListRow, StoreError> {
        let identity: Option<(Option<String>, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT exe_path, windows_service, systemd_unit FROM app_identity WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (exe_path, windows_service, systemd_unit) = identity.unwrap_or_default();
        Ok(AppListRow {
            display_name: AppListRow::display_name(
                id,
                exe_path.as_deref(),
                windows_service.as_deref(),
                systemd_unit.as_deref(),
            ),
            app_identity_id: id.to_owned(),
            exe_path: exe_path.filter(|p| p != UNKNOWN_PROCESS_EXE),
            windows_service,
            systemd_unit,
        })
    }

    /// Deletes buckets that start before `cutoff_unix_ms`, leaving app
    /// identities alone. Returns how many rows went.
    pub async fn prune_flows(&self, cutoff_unix_ms: i64) -> Result<u64, StoreError> {
        self.prune_flows_in_batches(cutoff_unix_ms, PRUNE_BATCH_ROWS)
            .await
    }

    /// Deletes in chunks, one transaction each, so the single writer is not
    /// held for long while a large backlog is cleared.
    async fn prune_flows_in_batches(
        &self,
        cutoff_unix_ms: i64,
        batch_rows: i64,
    ) -> Result<u64, StoreError> {
        let mut total = 0u64;
        loop {
            let deleted = self
                .writer
                .submit_returning(move |tx| {
                    Ok(tx.execute(
                        "DELETE FROM network_flows_1m WHERE id IN (
                             SELECT id FROM network_flows_1m WHERE bucket_start_unix_ms < ?1
                             ORDER BY bucket_start_unix_ms LIMIT ?2)",
                        params![cutoff_unix_ms, batch_rows],
                    )? as u64)
                })
                .await?;
            total += deleted;
            if deleted < batch_rows as u64 {
                return Ok(total);
            }
        }
    }

    /// Start of the oldest stored bucket, `None` when the table is empty.
    pub fn oldest_bucket(&self) -> Result<Option<i64>, StoreError> {
        let conn = self.pool.get()?;
        Ok(conn.query_row(
            "SELECT MIN(bucket_start_unix_ms) FROM network_flows_1m",
            [],
            |row| row.get(0),
        )?)
    }

    /// Apps with at least one flow bucket in `query`'s range, ordered by
    /// display name then id. An app whose identity row is missing is listed
    /// under its id.
    pub fn list_apps(&self, query: RowQuery) -> Result<Vec<AppListRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT f.app_identity_id, i.exe_path, i.windows_service, i.systemd_unit
             FROM (SELECT DISTINCT app_identity_id FROM network_flows_1m
                   WHERE bucket_start_unix_ms >= ?1 AND bucket_start_unix_ms < ?2) f
             LEFT JOIN app_identity i ON i.id = f.app_identity_id",
        )?;
        let mut apps = stmt
            .query_map(
                params![query.range.start_unix_ms(), query.range.end_unix_ms()],
                |row| {
                    let id: String = row.get(0)?;
                    let exe_path: Option<String> = row.get(1)?;
                    let windows_service: Option<String> = row.get(2)?;
                    let systemd_unit: Option<String> = row.get(3)?;
                    Ok(AppListRow {
                        display_name: AppListRow::display_name(
                            &id,
                            exe_path.as_deref(),
                            windows_service.as_deref(),
                            systemd_unit.as_deref(),
                        ),
                        app_identity_id: id,
                        exe_path: exe_path.filter(|p| p != UNKNOWN_PROCESS_EXE),
                        windows_service,
                        systemd_unit,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        apps.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
                .then_with(|| a.display_name.cmp(&b.display_name))
                .then_with(|| a.app_identity_id.cmp(&b.app_identity_id))
        });
        apps.truncate(query.limit as usize);
        Ok(apps)
    }

    /// Every persisted app identity id, sorted. A superset of the ids with
    /// recorded traffic (`network_flows_1m` references `app_identity`), and
    /// identities are upserted as soon as an app is attributed, so an app
    /// first seen shortly before a restart is known even though its first
    /// rollup was never flushed.
    pub fn known_app_ids(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare("SELECT id FROM app_identity ORDER BY id")?;
        let ids = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::test_support::open_test_store;
    use crate::Store;

    async fn app(store: &Store, exe: &str) -> String {
        let identity =
            uplink_core::identity::AppIdentity::new(exe, None, None, uplink_core::time::now());
        store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("upsert identity");
        identity.id
    }

    fn row(app: &str, bucket: i64, port: u16) -> FlowRow {
        FlowRow {
            key: FlowKey {
                app_identity_id: app.into(),
                bucket_start_unix_ms: bucket,
                proto: "tcp".into(),
                remote_ip: Some(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))),
                remote_port: Some(port),
            },
            remote_host: Some("example.com".into()),
            remote_host_source: Some("dns_observed".into()),
            bytes_sent: Some(120),
            bytes_recv: Some(6_000),
            connection_count: 2,
            enrichment: Some(EndpointEnrichmentRow {
                country_code: Some("US".into()),
                asn: Some(15_133),
                asn_org: Some("Edgecast".into()),
                city: Some("Los Angeles".into()),
                lat: Some(34.0522),
                lon: Some(-118.2437),
            }),
        }
    }

    fn all() -> RowQuery {
        RowQuery::new(TimeRange::from_unix_ms(i64::MIN, i64::MAX), 100)
    }

    fn range(start: i64, end: i64) -> RowQuery {
        RowQuery::new(TimeRange::from_unix_ms(start, end), 100)
    }

    #[tokio::test]
    async fn prune_flows_removes_only_older_buckets_and_keeps_identities() {
        let store = open_test_store().await;
        let id = app(&store, "/usr/bin/zed").await;
        let repo = store.network();
        repo.accumulate(vec![
            row(&id, 60_000, 443),
            row(&id, 120_000, 443),
            row(&id, 180_000, 443),
            row(&id, 240_000, 443),
        ])
        .await
        .expect("accumulate");

        assert_eq!(repo.prune_flows(180_000).await.expect("prune"), 2);
        let left: Vec<_> = repo
            .query_flows(all(), None)
            .expect("query")
            .iter()
            .map(|r| r.key.bucket_start_unix_ms)
            .collect();
        assert_eq!(left, [240_000, 180_000]);
        assert_eq!(repo.known_app_ids().expect("ids"), [id]);
        assert_eq!(repo.prune_flows(180_000).await.expect("prune again"), 0);
    }

    #[tokio::test]
    async fn prune_flows_clears_more_than_one_chunk() {
        let store = open_test_store().await;
        let id = app(&store, "/usr/bin/zed").await;
        let repo = store.network();
        let rows: Vec<_> = (0..7).map(|i| row(&id, i * 60_000, 443)).collect();
        repo.accumulate(rows).await.expect("accumulate");

        assert_eq!(
            repo.prune_flows_in_batches(5 * 60_000, 2)
                .await
                .expect("prune"),
            5
        );
        assert_eq!(repo.query_flows(all(), None).expect("query").len(), 2);
    }

    #[tokio::test]
    async fn list_apps_returns_apps_with_flows_in_range_ordered_by_name() {
        let store = open_test_store().await;
        let zed = app(&store, "/usr/bin/zed").await;
        let alpha = app(&store, "C:\\Program Files\\Alpha.exe").await;
        let idle = app(&store, "/usr/bin/idle").await;
        let _never = app(&store, "/usr/bin/never").await;
        let repo = store.network();
        repo.accumulate(vec![
            row(&zed, 0, 443),
            row(&alpha, 60_000, 443),
            row(&idle, 600_000, 443),
        ])
        .await
        .expect("accumulate");

        let apps = repo.list_apps(range(0, 120_000)).expect("apps");
        let names: Vec<_> = apps.iter().map(|a| a.display_name.as_str()).collect();
        assert_eq!(names, ["Alpha.exe", "zed"]);
        assert_eq!(apps[0].app_identity_id, alpha);
        assert_eq!(apps[1].exe_path.as_deref(), Some("/usr/bin/zed"));
        assert!(repo
            .list_apps(range(1_000_000, 2_000_000))
            .expect("none")
            .is_empty());
    }

    #[tokio::test]
    async fn list_apps_labels_the_unknown_process_and_orders_ties_by_id() {
        let store = open_test_store().await;
        let unknown = uplink_core::identity::AppIdentity::unknown(uplink_core::time::now());
        store
            .app_identities()
            .upsert(&unknown)
            .await
            .expect("unknown identity");
        let a = app(&store, "/opt/one/tool").await;
        let b = app(&store, "/opt/two/tool").await;
        let repo = store.network();
        repo.accumulate(vec![row(&unknown.id, 0, 1), row(&a, 0, 2), row(&b, 0, 3)])
            .await
            .expect("accumulate");

        let apps = repo.list_apps(range(0, 60_000)).expect("apps");
        let mut tools = [a, b];
        tools.sort();
        assert_eq!(apps[0].app_identity_id, tools[0]);
        assert_eq!(apps[1].app_identity_id, tools[1]);
        assert_eq!(apps[2].display_name, UNKNOWN_PROCESS_NAME);
        assert_eq!(apps[2].exe_path, None);
    }

    #[test]
    fn display_name_falls_back_to_unit_then_id() {
        assert_eq!(
            AppListRow::display_name("app-1", None, None, Some("x.service")),
            "x.service"
        );
        assert_eq!(AppListRow::display_name("app-1", None, None, None), "app-1");
        assert_eq!(
            AppListRow::display_name("app-1", Some("C:\\a\\b.exe"), Some("Dnscache"), None),
            "Dnscache"
        );
    }

    #[tokio::test]
    async fn rows_round_trip_full_and_sparse_across_apps() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let b = app(&store, "/usr/bin/b").await;
        let full = row(&a, 0, 443);
        let sparse = FlowRow {
            key: FlowKey {
                app_identity_id: b.clone(),
                bucket_start_unix_ms: 60_000,
                proto: "udp".into(),
                remote_ip: Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
                remote_port: None,
            },
            remote_host: None,
            remote_host_source: None,
            bytes_sent: None,
            bytes_recv: None,
            connection_count: 1,
            enrichment: None,
        };
        store
            .network()
            .accumulate(vec![full.clone(), sparse.clone()])
            .await
            .expect("accumulate");

        let repo = store.network();
        assert_eq!(
            repo.query_flows(all(), None).expect("all"),
            vec![sparse.clone(), full.clone()]
        );
        assert_eq!(repo.query_flows(all(), Some(&a)).expect("a"), vec![full]);
        let mut expected_ids = vec![a, b];
        expected_ids.sort();
        assert_eq!(repo.known_app_ids().expect("ids"), expected_ids);
    }

    #[tokio::test]
    async fn known_app_ids_include_identities_without_traffic_yet() {
        let store = open_test_store().await;
        let with_traffic = app(&store, "/usr/bin/a").await;
        let attributed_only = app(&store, "/usr/bin/b").await;
        store
            .network()
            .accumulate(vec![row(&with_traffic, 0, 443)])
            .await
            .expect("accumulate");
        let mut expected = vec![with_traffic, attributed_only];
        expected.sort();
        assert_eq!(store.network().known_app_ids().expect("ids"), expected);
    }

    #[tokio::test]
    async fn accumulate_sums_known_counts_and_keeps_unknown_as_none() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let known = row(&a, 0, 443);
        let unknown = FlowRow {
            bytes_sent: None,
            bytes_recv: None,
            ..row(&a, 0, 443)
        };
        let only_unknown = FlowRow {
            bytes_sent: None,
            bytes_recv: None,
            ..row(&a, 0, 80)
        };
        let repo = store.network();
        repo.accumulate(vec![known.clone(), unknown.clone(), only_unknown.clone()])
            .await
            .expect("first");
        repo.accumulate(vec![known, only_unknown.clone()])
            .await
            .expect("second");

        let rows = repo.query_flows(all(), None).expect("rows");
        let by_port = |port| {
            rows.iter()
                .find(|r| r.key.remote_port == Some(port))
                .expect("row for port")
        };
        assert_eq!(by_port(443).bytes_sent, Some(240));
        assert_eq!(by_port(443).bytes_recv, Some(12_000));
        assert_eq!(by_port(443).connection_count, 6);
        assert_eq!(by_port(80).bytes_sent, None, "unknown must never become 0");
        assert_eq!(by_port(80).bytes_recv, None);
        assert_eq!(by_port(80).connection_count, 4);
    }

    /// Once a bucket's remote endpoint has been enriched, a later
    /// `accumulate` call that carries no enrichment (e.g. a degraded
    /// collector tick) must not blank it out - same rule as `remote_host`.
    #[tokio::test]
    async fn accumulate_keeps_previously_known_enrichment_when_a_later_call_has_none() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let enriched = row(&a, 0, 443);
        let later_unenriched = FlowRow {
            enrichment: None,
            ..row(&a, 0, 443)
        };
        let repo = store.network();
        repo.accumulate(vec![enriched.clone()])
            .await
            .expect("first");
        repo.accumulate(vec![later_unenriched])
            .await
            .expect("second");

        let rows = repo.query_flows(all(), None).expect("rows");
        assert_eq!(
            rows[0].enrichment, enriched.enrichment,
            "enrichment must survive an unenriched follow-up accumulate call"
        );
    }

    fn flow(
        app: &str,
        bucket: i64,
        host: u8,
        port: u16,
        sent: Option<u64>,
        recv: Option<u64>,
    ) -> FlowRow {
        FlowRow {
            key: FlowKey {
                remote_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 1, 1, host))),
                ..row(app, bucket, port).key
            },
            bytes_sent: sent,
            bytes_recv: recv,
            connection_count: 1,
            ..row(app, bucket, port)
        }
    }

    fn window(start: i64, end: i64) -> TimeRange {
        TimeRange::from_unix_ms(start, end)
    }

    #[tokio::test]
    async fn snapshot_sums_per_endpoint_and_keeps_unknown_bytes_unknown() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let b = app(&store, "/usr/bin/b").await;
        let repo = store.network();
        repo.accumulate(vec![
            flow(&a, 0, 1, 443, Some(100), Some(1_000)),
            flow(&a, 60_000, 1, 443, Some(50), None),
            flow(&a, 120_000, 1, 443, None, Some(500)),
            flow(&b, 0, 1, 443, Some(7), Some(8)),
            flow(&a, 0, 2, 80, None, None),
            flow(&a, 60_000, 2, 80, None, None),
        ])
        .await
        .expect("accumulate");

        let snapshot = repo
            .snapshot_flows(window(0, 180_000), 10)
            .expect("snapshot");
        assert_eq!(snapshot.total_endpoints, 3);
        let busiest = &snapshot.flows[0];
        assert_eq!(busiest.app.app_identity_id, a);
        assert_eq!(busiest.app.display_name, "a");
        assert_eq!(busiest.remote_port, 443);
        assert_eq!(busiest.bytes_sent, Some(150));
        assert_eq!(busiest.bytes_recv, Some(1_500));
        assert_eq!(busiest.connection_count, 3);
        assert_eq!(busiest.first_bucket_unix_ms, 0);
        assert_eq!(busiest.last_bucket_unix_ms, 120_000);
        assert_eq!(busiest.remote_host.as_deref(), Some("example.com"));
        assert_eq!(busiest.remote_host_source.as_deref(), Some("dns_observed"));
        let enrichment = busiest.enrichment.as_ref().expect("enrichment survives");
        assert_eq!(enrichment.country_code.as_deref(), Some("US"));
        assert_eq!(enrichment.asn, Some(15_133));
        assert_eq!(enrichment.lat, Some(34.0522));
        assert_eq!(enrichment.city.as_deref(), Some("Los Angeles"));

        let unknown = snapshot.flows.last().expect("last");
        assert_eq!(unknown.remote_port, 80);
        assert_eq!(unknown.bytes_sent, None, "unknown must never become 0");
        assert_eq!(unknown.bytes_recv, None);
        assert_eq!(unknown.connection_count, 2);
    }

    #[tokio::test]
    async fn snapshot_window_includes_its_start_and_excludes_its_end() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let repo = store.network();
        repo.accumulate(vec![
            flow(&a, 59_999, 1, 1, Some(1), Some(1)),
            flow(&a, 60_000, 2, 2, Some(1), Some(1)),
            flow(&a, 119_999, 3, 3, Some(1), Some(1)),
            flow(&a, 120_000, 4, 4, Some(1), Some(1)),
        ])
        .await
        .expect("accumulate");

        let snapshot = repo
            .snapshot_flows(window(60_000, 120_000), 10)
            .expect("snapshot");
        let mut ports: Vec<_> = snapshot.flows.iter().map(|f| f.remote_port).collect();
        ports.sort();
        assert_eq!(ports, [2, 3]);
        assert_eq!(snapshot.total_endpoints, 2);
        assert_eq!(repo.oldest_bucket().expect("oldest"), Some(59_999));
        let empty = repo
            .snapshot_flows(window(500_000, 600_000), 10)
            .expect("empty");
        assert_eq!(empty, FlowSnapshot::default());
    }

    #[tokio::test]
    async fn snapshot_orders_by_traffic_then_connections_and_limits_with_the_full_count() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let repo = store.network();
        let mut chatty = flow(&a, 0, 4, 4, None, None);
        chatty.connection_count = 9;
        repo.accumulate(vec![
            flow(&a, 0, 1, 1, Some(10), Some(10)),
            flow(&a, 0, 2, 2, Some(500), None),
            flow(&a, 0, 3, 3, Some(40), Some(40)),
            flow(&a, 0, 5, 5, None, None),
            chatty,
        ])
        .await
        .expect("accumulate");

        let all = repo.snapshot_flows(window(0, 60_000), 10).expect("all");
        let ports: Vec<_> = all.flows.iter().map(|f| f.remote_port).collect();
        assert_eq!(ports, [2, 3, 1, 4, 5]);

        let cut = repo.snapshot_flows(window(0, 60_000), 2).expect("cut");
        let ports: Vec<_> = cut.flows.iter().map(|f| f.remote_port).collect();
        assert_eq!(ports, [2, 3]);
        assert_eq!(cut.total_endpoints, 5, "the count ignores the limit");
    }

    #[tokio::test]
    async fn flow_table_filters_by_app_and_counts_only_that_app() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let b = app(&store, "/usr/bin/b").await;
        let repo = store.network();
        repo.accumulate(vec![
            flow(&a, 0, 1, 443, Some(100), Some(100)),
            flow(&a, 60_000, 1, 443, Some(100), Some(100)),
            flow(&a, 60_000, 2, 80, Some(1), Some(1)),
            flow(&b, 0, 1, 443, Some(5), Some(5)),
            flow(&a, 120_000, 3, 3, Some(9), Some(9)),
        ])
        .await
        .expect("accumulate");

        let only_a = repo
            .flow_table(window(0, 120_000), Some(&a), 10)
            .expect("app a");
        assert_eq!(only_a.total_endpoints, 2, "range end is exclusive");
        assert!(only_a.flows.iter().all(|f| f.app.app_identity_id == a));
        assert_eq!(only_a.flows[0].bytes_sent, Some(200));

        let cut = repo
            .flow_table(window(0, 180_000), Some(&a), 1)
            .expect("cut");
        assert_eq!((cut.flows.len(), cut.total_endpoints), (1, 3));

        let everyone = repo.flow_table(window(0, 120_000), None, 10).expect("all");
        assert_eq!(everyone.total_endpoints, 3);
        assert_eq!(
            everyone,
            repo.snapshot_flows(window(0, 120_000), 10).expect("same")
        );
        let none = repo
            .flow_table(window(0, 120_000), Some("missing"), 10)
            .expect("missing app");
        assert_eq!(none, FlowSnapshot::default());
    }

    #[tokio::test]
    async fn snapshot_and_activity_read_through_the_bucket_index() {
        let store = open_test_store().await;
        let conn = store.network().pool.get().expect("reader");
        for (sql, params) in [
            (SNAPSHOT_SQL, 4),
            (SNAPSHOT_COUNT_SQL, 3),
            (ACTIVITY_SQL, 3),
        ] {
            let mut stmt = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("plan");
            let args: Vec<i64> = vec![0, 3_600_000, 60_000, 10];
            let details: Vec<String> = stmt
                .query_map(rusqlite::params_from_iter(&args[..params]), |r| r.get(3))
                .expect("plan rows")
                .collect::<rusqlite::Result<_>>()
                .expect("plan details");
            assert!(
                details
                    .iter()
                    .any(|d| d.contains("USING INDEX idx_network_flows_1m_bucket")
                        || d.contains("USING COVERING INDEX idx_network_flows_1m_bucket")),
                "bucket index unused: {details:?}"
            );
            assert!(
                !details
                    .iter()
                    .any(|d| d.starts_with("SCAN network_flows_1m")),
                "full scan: {details:?}"
            );
        }
    }

    #[tokio::test]
    async fn activity_buckets_start_at_the_range_start_and_include_empty_ones() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let repo = store.network();
        repo.accumulate(vec![
            flow(&a, 60_000, 1, 1, Some(10), Some(20)),
            flow(&a, 60_000, 2, 2, None, Some(5)),
            flow(&a, 300_000, 3, 3, None, None),
            flow(&a, 360_000, 3, 3, Some(1), None),
        ])
        .await
        .expect("accumulate");

        let rows = repo.activity(window(0, 420_000), 60_000).expect("activity");
        assert_eq!(rows.len(), 7);
        let at = |i: usize| (rows[i].bucket_start_unix_ms, rows[i].bytes, rows[i].entries);
        assert_eq!(at(0), (0, None, 0));
        assert_eq!(at(1), (60_000, Some(35), 2));
        assert_eq!(at(2), (120_000, None, 0));
        assert_eq!(at(5), (300_000, None, 1), "unknown bytes stay None");
        assert_eq!(at(6), (360_000, Some(1), 1));
    }

    #[tokio::test]
    async fn activity_counts_a_flow_once_per_wide_bucket() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let repo = store.network();
        repo.accumulate(vec![
            flow(&a, 0, 1, 1, Some(1), Some(1)),
            flow(&a, 60_000, 1, 1, Some(1), Some(1)),
            flow(&a, 120_000, 1, 1, Some(1), Some(1)),
            flow(&a, 120_000, 2, 2, Some(1), Some(1)),
            flow(&a, 180_000, 1, 1, Some(1), Some(1)),
        ])
        .await
        .expect("accumulate");

        let rows = repo
            .activity(window(0, 240_000), 180_000)
            .expect("activity");
        let got: Vec<_> = rows
            .iter()
            .map(|r| (r.bucket_start_unix_ms, r.bytes, r.entries))
            .collect();
        assert_eq!(got, [(0, Some(8), 2), (180_000, Some(2), 1)]);
    }

    #[tokio::test]
    async fn activity_caps_the_bucket_count() {
        let store = open_test_store().await;
        let rows = store
            .network()
            .activity(window(0, i64::MAX / 4), 1)
            .expect("activity");
        assert_eq!(rows.len() as i64, MAX_ACTIVITY_BUCKETS);
        assert!(store
            .network()
            .activity(window(10, 10), 60_000)
            .expect("empty range")
            .is_empty());
    }

    fn assert_rates(actual: &[Option<f64>], expected: &[Option<f64>]) {
        assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
        for (a, e) in actual.iter().zip(expected) {
            match (a, e) {
                (Some(a), Some(e)) => assert!((a - e).abs() < 1e-9, "{actual:?} vs {expected:?}"),
                _ => assert_eq!(a, e, "{actual:?} vs {expected:?}"),
            }
        }
    }

    #[tokio::test]
    async fn top_apps_history_ranks_by_bytes_with_per_bucket_rates_and_an_other_row() {
        let store = open_test_store().await;
        let big = app(&store, "/usr/bin/big").await;
        let small = app(&store, "/usr/bin/small").await;
        let tiny = app(&store, "/usr/bin/tiny").await;
        let degraded = app(&store, "/usr/bin/degraded").await;
        store
            .network()
            .accumulate(vec![
                flow(&small, 0, 1, 443, Some(300), Some(300)),
                flow(&big, 0, 1, 443, Some(600), Some(5_400)),
                flow(&big, 60_000, 1, 443, Some(12_000), None),
                flow(&big, 120_000, 1, 443, None, Some(18_000)),
                flow(&small, 60_000, 1, 443, Some(1_200), Some(0)),
                flow(&small, 120_000, 1, 443, Some(60), None),
                flow(&tiny, 0, 1, 443, Some(60), None),
                flow(&degraded, 0, 1, 443, None, None),
                flow(&degraded, 180_000, 1, 443, None, None),
            ])
            .await
            .expect("accumulate");

        let series = store
            .network()
            .top_apps_history(window(0, 240_000), 4, 2)
            .expect("history");

        assert_eq!(series.step_ms, 60_000);
        assert_eq!(series.bucket_starts, [0, 60_000, 120_000, 180_000]);
        let names: Vec<&str> = series
            .apps
            .iter()
            .map(|row| row.app.display_name.as_str())
            .collect();
        assert_eq!(names, ["big", "small"], "ordered by total bytes");
        assert_rates(
            &series.apps[0].values,
            &[Some(100.0), Some(200.0), Some(300.0), None],
        );
        assert_rates(
            &series.apps[1].values,
            &[Some(10.0), Some(20.0), Some(1.0), None],
        );
        assert_rates(&series.other, &[Some(1.0), Some(0.0), Some(0.0), None]);
        assert_rates(
            &series.total,
            &[Some(111.0), Some(220.0), Some(301.0), None],
        );
    }

    #[tokio::test]
    async fn top_apps_history_averages_minutes_inside_a_wide_step_and_is_empty_without_traffic() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        store
            .network()
            .accumulate(vec![
                flow(&a, 0, 1, 443, Some(6_000), None),
                flow(&a, 60_000, 1, 443, Some(18_000), None),
            ])
            .await
            .expect("accumulate");

        let wide = store
            .network()
            .top_apps_history(window(0, 120_000), 1, 5)
            .expect("history");
        assert_eq!(wide.step_ms, 120_000);
        assert_rates(&wide.apps[0].values, &[Some(200.0)]);

        let empty = store
            .network()
            .top_apps_history(window(10_000_000, 10_120_000), 2, 5)
            .expect("history");
        assert!(empty.apps.is_empty());
        assert_rates(&empty.total, &[None, None]);
        assert_rates(&empty.other, &[None, None]);
    }

    #[tokio::test]
    async fn traffic_history_reports_rates_and_skips_unknown_buckets() {
        let store = open_test_store().await;
        let a = app(&store, "/usr/bin/a").await;
        let b = app(&store, "/usr/bin/b").await;
        let unknown_bucket = FlowRow {
            bytes_sent: None,
            bytes_recv: None,
            ..row(&a, 120_000, 443)
        };
        store
            .network()
            .accumulate(vec![
                row(&a, 0, 443),
                row(&b, 0, 443),
                row(&a, 60_000, 443),
                unknown_bucket,
            ])
            .await
            .expect("accumulate");

        let range = TimeRange::from_unix_ms(0, 180_000);
        let total = store
            .network()
            .traffic_history(None, range, 100)
            .expect("total");
        assert_eq!(
            total.tx_bps,
            vec![
                Point {
                    ts_unix_ms: 0,
                    value: 4.0
                },
                Point {
                    ts_unix_ms: 60_000,
                    value: 2.0
                },
            ]
        );
        assert_eq!(
            total.rx_bps,
            vec![
                Point {
                    ts_unix_ms: 0,
                    value: 200.0
                },
                Point {
                    ts_unix_ms: 60_000,
                    value: 100.0
                },
            ]
        );
        let only_b = store
            .network()
            .traffic_history(Some(&b), range, 100)
            .expect("b");
        assert_eq!(
            only_b.tx_bps,
            vec![Point {
                ts_unix_ms: 0,
                value: 2.0
            }]
        );
    }
}
