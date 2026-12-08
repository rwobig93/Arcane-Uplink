//! [`FlowPersistence`] over `AppIdentityRepo` and `NetworkRepo`: identity
//! upserts, rollups and reads; unknown byte counts, geo and ASN stay
//! `None`.

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::network::common::FlowPersistence;
use uplink_core::identity::AppIdentity;
use uplink_proto::network::{
    ActivityPoint, AppRef, Direction, EndpointAsn, EndpointGeo, FlowRollup, FlowStat, FlowTable,
    FlowTableQuery, MapActivity, MapActivityQuery, MapSnapshot, MapSnapshotQuery, RemoteEndpoint,
    TrafficHistory, Transport,
};
use uplink_proto::query::{EventQuery, HistoryQuery, TimeRange};
use uplink_store::repos::app_identity::AppIdentityRepo;
use uplink_store::repos::network::{
    EndpointEnrichmentRow, FlowKey, FlowRow, NetworkRepo, SnapshotFlow, FLOW_BUCKET_MS,
};

use super::labels::{HostSourceColumn, StoreLabel};
use super::StoreBridge;

pub struct StoreFlowPersistence {
    identities: AppIdentityRepo,
    network: NetworkRepo,
}

impl StoreFlowPersistence {
    pub fn new(identities: AppIdentityRepo, network: NetworkRepo) -> Self {
        Self {
            identities,
            network,
        }
    }

    fn row(rollup: FlowRollup) -> FlowRow {
        FlowRow {
            key: FlowKey {
                app_identity_id: rollup.app_identity_id,
                bucket_start_unix_ms: rollup.bucket_start_unix_ms,
                proto: rollup.transport.store_label().to_string(),
                remote_ip: Some(rollup.remote.ip),
                remote_port: Some(rollup.remote.port),
            },
            enrichment: Self::enrichment_row(rollup.remote.geo, rollup.remote.asn),
            remote_host: rollup.remote.host,
            remote_host_source: HostSourceColumn::write(rollup.remote.host_source),
            bytes_sent: rollup.bytes_sent,
            bytes_recv: rollup.bytes_recv,
            connection_count: rollup.connection_count,
        }
    }

    /// `None` unless at least one of geo/ASN is known - an empty-but-present
    /// row must never be stored as "known" enrichment.
    fn enrichment_row(
        geo: Option<EndpointGeo>,
        asn: Option<EndpointAsn>,
    ) -> Option<EndpointEnrichmentRow> {
        if geo.is_none() && asn.is_none() {
            return None;
        }
        let geo = geo.unwrap_or_default();
        Some(EndpointEnrichmentRow {
            country_code: geo.country_code,
            asn: asn.as_ref().map(|a| a.number),
            asn_org: asn.and_then(|a| a.org),
            city: geo.city,
            lat: geo.lat,
            lon: geo.lon,
        })
    }

    /// Rebuilds `RemoteEndpoint::geo`/`asn` from a stored row. `None` for
    /// both when the row carries no enrichment at all.
    fn geo_and_asn(
        row: Option<EndpointEnrichmentRow>,
    ) -> (Option<EndpointGeo>, Option<EndpointAsn>) {
        let Some(row) = row else {
            return (None, None);
        };
        let geo = (row.country_code.is_some()
            || row.city.is_some()
            || row.lat.is_some()
            || row.lon.is_some())
        .then_some(EndpointGeo {
            lat: row.lat,
            lon: row.lon,
            country_code: row.country_code,
            city: row.city,
        });
        let asn = row.asn.map(|number| EndpointAsn {
            number,
            org: row.asn_org,
        });
        (geo, asn)
    }

    /// `tx_bps`/`rx_bps` average the window total over `window_secs`;
    /// direction, pid and idle time are not stored. The last bucket's end
    /// is the last-seen time.
    fn snapshot_flow(flow: SnapshotFlow, window_secs: f64) -> Result<FlowStat, PersistError> {
        let (geo, asn) = Self::geo_and_asn(flow.enrichment);
        let mut remote = RemoteEndpoint::new(
            flow.remote_ip,
            flow.remote_port,
            flow.remote_host,
            HostSourceColumn::read(flow.remote_host_source.as_deref())?,
        );
        remote.geo = geo;
        remote.asn = asn;
        let rate = |bytes: Option<u64>| bytes.map(|b| b as f64 / window_secs);
        Ok(FlowStat {
            app: AppRef {
                app_identity_id: flow.app.app_identity_id,
                display_name: flow.app.display_name,
                exe_path: flow.app.exe_path,
                pid: None,
                services: flow.app.windows_service.into_iter().collect(),
                systemd_unit: flow.app.systemd_unit,
                system_process: false,
            },
            transport: Transport::from_store_label(&flow.proto)?,
            direction: Direction::Unknown,
            remote,
            bytes_sent: flow.bytes_sent,
            bytes_recv: flow.bytes_recv,
            tx_bps: rate(flow.bytes_sent),
            rx_bps: rate(flow.bytes_recv),
            connection_count: flow.connection_count,
            first_seen_unix_ms: flow.first_bucket_unix_ms,
            last_seen_unix_ms: flow.last_bucket_unix_ms + FLOW_BUCKET_MS,
            idle_secs: None,
        })
    }

    fn rollup(row: FlowRow) -> Result<FlowRollup, PersistError> {
        let (Some(ip), Some(port)) = (row.key.remote_ip, row.key.remote_port) else {
            return Err(PersistError(format!(
                "flow row for app '{}' has no remote endpoint",
                row.key.app_identity_id
            )));
        };
        let (geo, asn) = Self::geo_and_asn(row.enrichment);
        let mut remote = RemoteEndpoint::new(
            ip,
            port,
            row.remote_host,
            HostSourceColumn::read(row.remote_host_source.as_deref())?,
        );
        remote.geo = geo;
        remote.asn = asn;
        Ok(FlowRollup {
            bucket_start_unix_ms: row.key.bucket_start_unix_ms,
            transport: Transport::from_store_label(&row.key.proto)?,
            remote,
            app_identity_id: row.key.app_identity_id,
            bytes_sent: row.bytes_sent,
            bytes_recv: row.bytes_recv,
            connection_count: row.connection_count,
        })
    }
}

#[async_trait]
impl FlowPersistence for StoreFlowPersistence {
    async fn upsert_identity(&self, identity: AppIdentity) -> Result<(), PersistError> {
        self.identities
            .upsert(&identity)
            .await
            .map_err(StoreBridge::error)
    }

    async fn record_rollups(&self, rows: Vec<FlowRollup>) -> Result<(), PersistError> {
        let rows = rows.into_iter().map(Self::row).collect();
        self.network
            .accumulate(rows)
            .await
            .map_err(StoreBridge::error)
    }

    async fn query_flows(
        &self,
        query: EventQuery,
        app_identity_id: Option<String>,
    ) -> Result<Vec<FlowRollup>, PersistError> {
        self.network
            .query_flows(StoreBridge::rows(query), app_identity_id.as_deref())
            .map_err(StoreBridge::error)?
            .into_iter()
            .map(Self::rollup)
            .collect()
    }

    async fn traffic_history(
        &self,
        app_identity_id: Option<String>,
        query: HistoryQuery,
    ) -> Result<TrafficHistory, PersistError> {
        let series = self
            .network
            .traffic_history(
                app_identity_id.as_deref(),
                StoreBridge::range(query.range),
                query.effective_max_points() as usize,
            )
            .map_err(StoreBridge::error)?;
        Ok(TrafficHistory {
            app_identity_id,
            tx_bps: StoreBridge::points(series.tx_bps),
            rx_bps: StoreBridge::points(series.rx_bps),
        })
    }

    async fn list_apps(&self, query: EventQuery) -> Result<Vec<AppRef>, PersistError> {
        Ok(self
            .network
            .list_apps(StoreBridge::rows(query))
            .map_err(StoreBridge::error)?
            .into_iter()
            .map(|row| AppRef {
                app_identity_id: row.app_identity_id,
                display_name: row.display_name,
                exe_path: row.exe_path,
                pid: None,
                services: row.windows_service.into_iter().collect(),
                systemd_unit: row.systemd_unit,
                system_process: false,
            })
            .collect())
    }

    async fn map_snapshot(&self, query: MapSnapshotQuery) -> Result<MapSnapshot, PersistError> {
        let query = query.clamped();
        let end = query.at_unix_ms;
        let start = end.saturating_sub(i64::from(query.window_ms));
        let snapshot = self
            .network
            .snapshot_flows(StoreBridge::range(TimeRange::new(start, end)), query.limit)
            .map_err(StoreBridge::error)?;
        let window_secs = f64::from(query.window_ms) / 1_000.0;
        let flows = snapshot
            .flows
            .into_iter()
            .map(|flow| Self::snapshot_flow(flow, window_secs))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(MapSnapshot {
            at_unix_ms: query.at_unix_ms,
            window_ms: query.window_ms,
            truncated: (flows.len() as u32) < snapshot.total_endpoints,
            total_endpoints: snapshot.total_endpoints,
            flows,
            oldest_unix_ms: self.network.oldest_bucket().map_err(StoreBridge::error)?,
        })
    }

    async fn map_activity(&self, query: MapActivityQuery) -> Result<MapActivity, PersistError> {
        let bucket_ms = query.bucket_ms();
        let points = self
            .network
            .activity(StoreBridge::range(query.range), i64::from(bucket_ms))
            .map_err(StoreBridge::error)?
            .into_iter()
            .map(|row| ActivityPoint {
                bucket_start_unix_ms: row.bucket_start_unix_ms,
                bytes: row.bytes,
                entries: row.entries,
            })
            .collect();
        Ok(MapActivity {
            bucket_ms,
            points,
            oldest_unix_ms: self.network.oldest_bucket().map_err(StoreBridge::error)?,
        })
    }

    async fn flow_table(&self, query: FlowTableQuery) -> Result<FlowTable, PersistError> {
        let query = query.clamped();
        let range = query.range;
        let snapshot = self
            .network
            .flow_table(
                StoreBridge::range(range),
                query.app_identity_id.as_deref(),
                query.limit,
            )
            .map_err(StoreBridge::error)?;
        let range_secs = (range.duration_ms().max(1) as f64) / 1_000.0;
        let flows = snapshot
            .flows
            .into_iter()
            .map(|flow| Self::snapshot_flow(flow, range_secs))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(FlowTable {
            range,
            truncated: (flows.len() as u32) < snapshot.total_endpoints,
            total_endpoints: snapshot.total_endpoints,
            flows,
            oldest_unix_ms: self.network.oldest_bucket().map_err(StoreBridge::error)?,
        })
    }

    async fn known_app_ids(&self) -> Result<Vec<String>, PersistError> {
        self.network.known_app_ids().map_err(StoreBridge::error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::TempStore;
    use uplink_proto::network::HostSource;
    use uplink_proto::query::SeriesPoint;

    fn rollup(identity: &AppIdentity, bucket: i64, bytes: Option<u64>) -> FlowRollup {
        FlowRollup {
            bucket_start_unix_ms: bucket,
            app_identity_id: identity.id.clone(),
            transport: Transport::Tcp,
            remote: RemoteEndpoint::new([93, 184, 216, 34].into(), 443, None, HostSource::None),
            bytes_sent: bytes,
            bytes_recv: bytes,
            connection_count: 1,
        }
    }

    #[tokio::test]
    async fn rollups_round_trip_and_unknown_bytes_are_never_zeroed() {
        let temp = TempStore::open().await;
        let flows = StoreFlowPersistence::new(temp.store.app_identities(), temp.store.network());
        let a = AppIdentity::new("/usr/bin/a", None, None, uplink_core::time::now());
        let b = AppIdentity::new("/usr/bin/b", None, None, uplink_core::time::now());
        flows.upsert_identity(a.clone()).await.unwrap();
        flows.upsert_identity(b.clone()).await.unwrap();

        let known = FlowRollup {
            remote: RemoteEndpoint::new(
                "2606:4700::1111".parse().unwrap(),
                853,
                Some("one.one.one.one".into()),
                HostSource::DnsObserved,
            ),
            ..rollup(&a, 0, Some(6_000))
        };
        let unknown = FlowRollup {
            transport: Transport::Udp,
            ..rollup(&a, 60_000, None)
        };
        let other_app = FlowRollup {
            remote: RemoteEndpoint {
                host: Some("rdns.example".into()),
                host_source: HostSource::ReverseDns,
                ..rollup(&b, 120_000, None).remote
            },
            ..rollup(&b, 120_000, Some(120))
        };
        flows
            .record_rollups(vec![known.clone(), unknown.clone(), other_app.clone()])
            .await
            .unwrap();

        let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
        assert_eq!(
            flows.query_flows(query, None).await.unwrap(),
            vec![other_app, unknown.clone(), known.clone()]
        );
        assert_eq!(
            flows.query_flows(query, Some(a.id.clone())).await.unwrap(),
            vec![unknown, known]
        );

        let history = flows
            .traffic_history(
                Some(a.id.clone()),
                HistoryQuery::new(TimeRange::new(0, 180_000), 100),
            )
            .await
            .unwrap();
        let rate = SeriesPoint {
            ts_unix_ms: 0,
            value: 100.0,
        };
        assert_eq!(
            history,
            TrafficHistory {
                app_identity_id: Some(a.id.clone()),
                tx_bps: vec![rate],
                rx_bps: vec![rate],
            },
            "the unknown-bytes bucket is omitted, not charted as 0"
        );

        let mut ids = vec![a.id, b.id];
        ids.sort();
        assert_eq!(flows.known_app_ids().await.unwrap(), ids);
    }

    #[tokio::test]
    async fn a_map_snapshot_maps_stored_flows_to_window_average_flow_stats() {
        let temp = TempStore::open().await;
        let flows = StoreFlowPersistence::new(temp.store.app_identities(), temp.store.network());
        let a = AppIdentity::new("/usr/bin/a", None, None, uplink_core::time::now());
        flows.upsert_identity(a.clone()).await.unwrap();
        let located = RemoteEndpoint {
            geo: Some(EndpointGeo {
                lat: Some(59.3247),
                lon: Some(18.056),
                country_code: Some("SE".into()),
                city: Some("Stockholm".into()),
            }),
            asn: Some(EndpointAsn {
                number: 29_518,
                org: Some("Bredband2".into()),
            }),
            ..RemoteEndpoint::new(
                [93, 184, 216, 34].into(),
                443,
                Some("edge.example".into()),
                HostSource::DnsObserved,
            )
        };
        let busy = |bucket, remote: &RemoteEndpoint| FlowRollup {
            remote: remote.clone(),
            bytes_sent: Some(6_000),
            bytes_recv: Some(30_000),
            ..rollup(&a, bucket, None)
        };
        let quiet = FlowRollup {
            remote: RemoteEndpoint::new([1, 1, 1, 1].into(), 53, None, HostSource::None),
            ..rollup(&a, 240_000, None)
        };
        flows
            .record_rollups(vec![
                busy(0, &located),
                busy(60_000, &located),
                quiet,
                busy(900_000, &located),
            ])
            .await
            .unwrap();

        let snapshot = flows
            .map_snapshot(MapSnapshotQuery::new(300_000, 300_000, 10))
            .await
            .unwrap();
        assert_eq!(snapshot.at_unix_ms, 300_000);
        assert_eq!(snapshot.window_ms, 300_000);
        assert_eq!(snapshot.total_endpoints, 2);
        assert!(!snapshot.truncated);
        assert_eq!(snapshot.oldest_unix_ms, Some(0));

        let [first, second] = &snapshot.flows[..] else {
            panic!("two flows expected: {:?}", snapshot.flows);
        };
        assert_eq!(first.remote, located);
        assert_eq!(first.direction, Direction::Unknown);
        assert_eq!(first.app.pid, None);
        assert_eq!(first.app.display_name, "a");
        assert_eq!(
            (first.bytes_sent, first.bytes_recv),
            (Some(12_000), Some(60_000))
        );
        assert_eq!((first.tx_bps, first.rx_bps), (Some(40.0), Some(200.0)));
        assert_eq!(first.connection_count, 2);
        assert_eq!(
            (first.first_seen_unix_ms, first.last_seen_unix_ms),
            (0, 120_000)
        );
        assert_eq!(first.idle_secs, None);
        assert_eq!(second.remote.geo, None);
        assert_eq!(
            (second.bytes_sent, second.tx_bps, second.rx_bps),
            (None, None, None),
            "unknown bytes stay unknown"
        );

        let cut = flows
            .map_snapshot(MapSnapshotQuery::new(300_000, 300_000, 1))
            .await
            .unwrap();
        assert_eq!(
            (cut.flows.len(), cut.total_endpoints, cut.truncated),
            (1, 2, true)
        );

        let before_data = flows
            .map_snapshot(MapSnapshotQuery::new(-1_000_000, 300_000, 10))
            .await
            .unwrap();
        assert!(before_data.flows.is_empty());
        assert_eq!(before_data.oldest_unix_ms, Some(0));

        let wide = TimeRange::new(0, 1_000_000);
        let table = flows
            .flow_table(FlowTableQuery::new(wide, Some(a.id.clone()), 10))
            .await
            .unwrap();
        assert_eq!((table.total_endpoints, table.flows.len()), (2, 2));
        assert_eq!(table.flows[0].bytes_sent, Some(18_000));
        assert_eq!(table.flows[0].tx_bps, Some(18.0));
        let other = flows
            .flow_table(FlowTableQuery::new(wide, Some("missing".into()), 10))
            .await
            .unwrap();
        assert!(other.flows.is_empty() && !other.truncated);
    }

    #[tokio::test]
    async fn map_activity_reports_whole_minute_buckets_with_the_oldest_row() {
        let temp = TempStore::open().await;
        let flows = StoreFlowPersistence::new(temp.store.app_identities(), temp.store.network());
        let a = AppIdentity::new("/usr/bin/a", None, None, uplink_core::time::now());
        flows.upsert_identity(a.clone()).await.unwrap();
        flows
            .record_rollups(vec![rollup(&a, 60_000, Some(5))])
            .await
            .unwrap();

        let query = MapActivityQuery::new(TimeRange::new(0, 180_000), 200);
        let activity = flows.map_activity(query).await.unwrap();
        assert_eq!(activity.bucket_ms, 60_000);
        assert_eq!(activity.oldest_unix_ms, Some(60_000));
        let got: Vec<_> = activity
            .points
            .iter()
            .map(|p| (p.bucket_start_unix_ms, p.bytes, p.entries))
            .collect();
        assert_eq!(
            got,
            [(0, None, 0), (60_000, Some(10), 1), (120_000, None, 0)]
        );
    }

    /// A flow rollup persisted with full geo/ASN enrichment reads back
    /// identically - the same detail live data carries must not
    /// be lost by a round trip through the store. A sibling
    /// endpoint with no enrichment at all reads back `None`, never an
    /// empty-but-present record.
    #[tokio::test]
    async fn a_persisted_flow_reads_back_with_its_geo_and_asn() {
        let temp = TempStore::open().await;
        let flows = StoreFlowPersistence::new(temp.store.app_identities(), temp.store.network());
        let a = AppIdentity::new("/usr/bin/a", None, None, uplink_core::time::now());
        flows.upsert_identity(a.clone()).await.unwrap();

        let enriched_remote = RemoteEndpoint {
            geo: Some(uplink_proto::network::EndpointGeo {
                lat: Some(59.3247),
                lon: Some(18.056),
                country_code: Some("SE".into()),
                city: Some("Stockholm".into()),
            }),
            asn: Some(uplink_proto::network::EndpointAsn {
                number: 29_518,
                org: Some("Bredband2".into()),
            }),
            ..RemoteEndpoint::new([93, 184, 216, 34].into(), 443, None, HostSource::None)
        };
        let enriched = FlowRollup {
            remote: enriched_remote,
            ..rollup(&a, 0, Some(100))
        };
        let unenriched = FlowRollup {
            remote: RemoteEndpoint::new([1, 1, 1, 1].into(), 53, None, HostSource::None),
            ..rollup(&a, 60_000, Some(50))
        };
        flows
            .record_rollups(vec![enriched.clone(), unenriched.clone()])
            .await
            .unwrap();

        let query = EventQuery::new(TimeRange::new(0, i64::MAX), 10);
        let read_back = flows.query_flows(query, None).await.unwrap();
        assert_eq!(read_back, vec![unenriched.clone(), enriched.clone()]);
        assert_eq!(
            read_back[0].remote.geo, None,
            "unenriched stays None, not empty"
        );
        assert_eq!(read_back[0].remote.asn, None);
        assert_eq!(read_back[1].remote.geo, enriched.remote.geo);
        assert_eq!(read_back[1].remote.asn, enriched.remote.asn);
    }
}
