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

use std::net::IpAddr;

use rusqlite::params;

use crate::error::StoreError;
use crate::lttb::lttb;
use crate::pool::ReaderPool;
use crate::query::{Point, RowQuery, TimeRange};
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

/// One flow bucket row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowRow {
    pub key: FlowKey,
    pub remote_host: Option<String>,
    /// Where `remote_host` came from (caller label, e.g. `dns_observed`).
    pub remote_host_source: Option<String>,
    pub bytes_sent: Option<u64>,
    pub bytes_recv: Option<u64>,
    pub connection_count: u64,
}

/// Downsampled send/receive rates in bytes per second.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrafficSeries {
    pub tx_bps: Vec<Point>,
    pub rx_bps: Vec<Point>,
}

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
                         remote_port, proto, bytes_sent, bytes_recv, connection_count)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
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
                        connection_count = connection_count + excluded.connection_count",
                )?;
                for row in &rows {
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
                    remote_host_source, bytes_sent, bytes_recv, connection_count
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

    /// Every app identity id with recorded traffic, sorted.
    pub fn known_app_ids(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT app_identity_id FROM network_flows_1m ORDER BY app_identity_id",
        )?;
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
        }
    }

    fn all() -> RowQuery {
        RowQuery::new(TimeRange::from_unix_ms(i64::MIN, i64::MAX), 100)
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
