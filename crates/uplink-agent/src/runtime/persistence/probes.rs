//! [`ProbePersistence`] over `ProbesRepo`: full `ProbeRun`s with hop stats.

use std::net::IpAddr;

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::reachability::common::{incident_summary_named, ProbePersistence};
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint, UnixMs};
use uplink_proto::reachability::{
    CauseBasis, HopBlameRecord, HopEnrichment, HopStat, IncidentAnalysis, PingSummary,
    ProbeFailure, ProbeFailureKind, ProbeMode, ProbeRun, ReachabilityEvent, ReachabilityEventKind,
    ReachabilityEventRecord,
};
use uplink_store::repos::probes::{
    BlameFilter, BlameRow, HopEnrichmentRow, HopRow, PingSummaryRow, ProbeAnalysisRow,
    ProbeFailureRow, ProbeRunRow, ProbesRepo, ReachabilityEventRow,
};

use super::labels::{ProtocolColumns, StoreLabel};
use super::{BlockingRead, StoreBridge};

pub struct StoreProbePersistence {
    repo: ProbesRepo,
}

impl StoreProbePersistence {
    pub fn new(repo: ProbesRepo) -> Self {
        Self { repo }
    }
}

/// Proto <-> store row mapping.
struct ProbeRows;

impl ProbeRows {
    fn row(run: &ProbeRun) -> ProbeRunRow {
        let (protocol, port) = ProtocolColumns::write(run.protocol);
        let PingSummary {
            sent,
            received,
            loss_pct,
            rtt_min_ms,
            rtt_avg_ms,
            rtt_max_ms,
            jitter_ms,
        } = run.ping;
        ProbeRunRow {
            target_id: run.target_id.clone(),
            started_unix_ms: run.started_unix_ms,
            finished_unix_ms: run.finished_unix_ms,
            resolved_address: run.resolved_address,
            protocol,
            port,
            mode: run.mode.store_label().to_string(),
            ping: PingSummaryRow {
                sent,
                received,
                loss_pct,
                rtt_min_ms,
                rtt_avg_ms,
                rtt_max_ms,
                jitter_ms,
            },
            hops: run.hops.iter().cloned().map(Self::hop_row).collect(),
            destination_reached: run.destination_reached,
            failure: run.failure.as_ref().map(|failure| ProbeFailureRow {
                kind: failure.kind.store_label().to_string(),
                message: failure.message.clone(),
            }),
        }
    }

    fn hop_row(hop: HopStat) -> HopRow {
        let HopStat {
            ttl,
            address,
            sent,
            received,
            loss_pct,
            rtt_min_ms,
            rtt_avg_ms,
            rtt_max_ms,
            jitter_ms,
            last_rtt_ms,
            enrichment,
        } = hop;
        HopRow {
            ttl,
            address,
            sent,
            received,
            loss_pct,
            rtt_min_ms,
            rtt_avg_ms,
            rtt_max_ms,
            jitter_ms,
            last_rtt_ms,
            enrichment: enrichment.map(|e| HopEnrichmentRow {
                rdns: e.rdns,
                asn: e.asn,
                as_name: e.as_name,
                country: e.country,
                lat: e.lat,
                lon: e.lon,
                city: e.city,
            }),
        }
    }

    fn run(row: ProbeRunRow) -> Result<ProbeRun, PersistError> {
        let PingSummaryRow {
            sent,
            received,
            loss_pct,
            rtt_min_ms,
            rtt_avg_ms,
            rtt_max_ms,
            jitter_ms,
        } = row.ping;
        Ok(ProbeRun {
            protocol: ProtocolColumns::read(&row.protocol, row.port)?,
            mode: ProbeMode::from_store_label(&row.mode)?,
            failure: row
                .failure
                .map(|failure| {
                    Ok::<_, PersistError>(ProbeFailure {
                        kind: ProbeFailureKind::from_store_label(&failure.kind)?,
                        message: failure.message,
                    })
                })
                .transpose()?,
            target_id: row.target_id,
            started_unix_ms: row.started_unix_ms,
            finished_unix_ms: row.finished_unix_ms,
            resolved_address: row.resolved_address,
            ping: PingSummary {
                sent,
                received,
                loss_pct,
                rtt_min_ms,
                rtt_avg_ms,
                rtt_max_ms,
                jitter_ms,
            },
            hops: row.hops.into_iter().map(Self::hop).collect(),
            destination_reached: row.destination_reached,
        })
    }

    fn event_row(
        event: &ReachabilityEvent,
        target_name: &str,
    ) -> Result<ReachabilityEventRow, PersistError> {
        Ok(ReachabilityEventRow {
            target_id: event.target_id().to_string(),
            ts_unix_ms: event.ts_unix_ms(),
            kind: event.kind().store_label().to_string(),
            summary: incident_summary_named(event, target_name),
            event_json: serde_json::to_string(event)
                .map_err(|err| PersistError(format!("encoding reachability event: {err}")))?,
        })
    }

    fn event_record(row: ReachabilityEventRow) -> Result<ReachabilityEventRecord, PersistError> {
        Ok(ReachabilityEventRecord {
            event: serde_json::from_str(&row.event_json)
                .map_err(|err| PersistError(format!("decoding reachability event: {err}")))?,
            summary: row.summary,
        })
    }

    fn analysis_row(
        event: &ReachabilityEvent,
        analysis: &IncidentAnalysis,
    ) -> Result<ProbeAnalysisRow, PersistError> {
        Ok(ProbeAnalysisRow {
            target_id: event.target_id().to_string(),
            kind: event.kind().store_label().to_string(),
            ts_unix_ms: event.ts_unix_ms(),
            cause_ttl: analysis.cause.ttl,
            cause_address: analysis.cause.address,
            cause_asn: analysis.cause.enrichment.as_ref().and_then(|e| e.asn),
            basis: analysis.basis.store_label().to_string(),
            analysis_json: serde_json::to_string(analysis)
                .map_err(|err| PersistError(format!("encoding incident analysis: {err}")))?,
        })
    }

    fn blame_record(row: BlameRow) -> Result<HopBlameRecord, PersistError> {
        Ok(HopBlameRecord {
            kind: ReachabilityEventKind::from_store_label(&row.kind)?,
            basis: CauseBasis::from_store_label(&row.basis)?,
            target_name: row.target_id.clone(),
            target_id: row.target_id,
            ts_unix_ms: row.ts_unix_ms,
            ttl: row.cause_ttl,
            address: row.cause_address,
            summary: row.summary.unwrap_or_default(),
        })
    }

    fn hop(row: HopRow) -> HopStat {
        HopStat {
            ttl: row.ttl,
            address: row.address,
            sent: row.sent,
            received: row.received,
            loss_pct: row.loss_pct,
            rtt_min_ms: row.rtt_min_ms,
            rtt_avg_ms: row.rtt_avg_ms,
            rtt_max_ms: row.rtt_max_ms,
            jitter_ms: row.jitter_ms,
            last_rtt_ms: row.last_rtt_ms,
            enrichment: row.enrichment.map(|e| HopEnrichment {
                rdns: e.rdns,
                asn: e.asn,
                as_name: e.as_name,
                country: e.country,
                lat: e.lat,
                lon: e.lon,
                city: e.city,
            }),
        }
    }
}

#[async_trait]
impl ProbePersistence for StoreProbePersistence {
    async fn record_run(&self, run: &ProbeRun) -> Result<(), PersistError> {
        self.repo
            .record_run(ProbeRows::row(run))
            .await
            .map(drop)
            .map_err(StoreBridge::error)
    }

    async fn query_runs(
        &self,
        target_id: &str,
        query: EventQuery,
    ) -> Result<Vec<ProbeRun>, PersistError> {
        let target_id = target_id.to_string();
        BlockingRead::run(&self.repo, move |repo| {
            repo.query_runs(&target_id, StoreBridge::rows(query))
                .map_err(StoreBridge::error)?
                .into_iter()
                .map(ProbeRows::run)
                .collect()
        })
        .await
    }

    async fn latency_history(
        &self,
        target_id: &str,
        query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        let target_id = target_id.to_string();
        BlockingRead::run(&self.repo, move |repo| {
            repo.latency_history(
                &target_id,
                StoreBridge::range(query.range),
                query.effective_max_points() as usize,
            )
            .map(StoreBridge::points)
            .map_err(StoreBridge::error)
        })
        .await
    }

    async fn record_event(
        &self,
        event: &ReachabilityEvent,
        target_name: &str,
    ) -> Result<(), PersistError> {
        self.repo
            .record_event(ProbeRows::event_row(event, target_name)?)
            .await
            .map_err(StoreBridge::error)
    }

    async fn query_events(
        &self,
        target_id: Option<&str>,
        query: EventQuery,
    ) -> Result<Vec<ReachabilityEventRecord>, PersistError> {
        let target_id = target_id.map(str::to_string);
        BlockingRead::run(&self.repo, move |repo| {
            repo.query_events(target_id.as_deref(), StoreBridge::rows(query))
                .map_err(StoreBridge::error)?
                .into_iter()
                .map(ProbeRows::event_record)
                .collect()
        })
        .await
    }

    async fn record_analysis(
        &self,
        event: &ReachabilityEvent,
        analysis: &IncidentAnalysis,
    ) -> Result<(), PersistError> {
        self.repo
            .record_analysis(ProbeRows::analysis_row(event, analysis)?)
            .await
            .map_err(StoreBridge::error)
    }

    async fn query_analysis(
        &self,
        target_id: &str,
        kind: ReachabilityEventKind,
        ts_unix_ms: UnixMs,
    ) -> Result<Option<IncidentAnalysis>, PersistError> {
        let target_id = target_id.to_string();
        let kind = kind.store_label().to_string();
        BlockingRead::run(&self.repo, move |repo| {
            repo.query_analysis(&target_id, &kind, ts_unix_ms)
                .map_err(StoreBridge::error)?
                .map(|row| {
                    serde_json::from_str(&row.analysis_json)
                        .map_err(|err| PersistError(format!("decoding incident analysis: {err}")))
                })
                .transpose()
        })
        .await
    }

    async fn query_blame_history(
        &self,
        address: Option<IpAddr>,
        target_id: Option<&str>,
        ttl: Option<u8>,
        query: EventQuery,
    ) -> Result<Vec<HopBlameRecord>, PersistError> {
        let filter = match (address, target_id, ttl) {
            (Some(address), ..) => BlameFilter::Address(address),
            (None, Some(target_id), Some(ttl)) => BlameFilter::TargetHop {
                target_id: target_id.to_string(),
                ttl,
            },
            _ => {
                return Err(PersistError(
                    "a blame history needs an address, or a target and a hop".into(),
                ))
            }
        };
        BlockingRead::run(&self.repo, move |repo| {
            repo.query_blame_history(&filter, StoreBridge::rows(query))
                .map_err(StoreBridge::error)?
                .into_iter()
                .map(ProbeRows::blame_record)
                .collect()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::TempStore;
    use uplink_proto::query::TimeRange;
    use uplink_proto::reachability::ProbeProtocol;

    fn full_run(started: i64) -> ProbeRun {
        ProbeRun {
            target_id: "t1".into(),
            started_unix_ms: started,
            finished_unix_ms: started + 1_234,
            resolved_address: Some("2606:4700::1111".parse().unwrap()),
            protocol: ProbeProtocol::Tcp { port: 443 },
            mode: ProbeMode::Privileged,
            ping: PingSummary {
                sent: 10,
                received: 9,
                loss_pct: 10.000_000_000_000_002,
                rtt_min_ms: Some(0.1),
                rtt_avg_ms: Some(12.345_678_901_234_567),
                rtt_max_ms: Some(40.0),
                jitter_ms: Some(0.333_333_333_333_333_3),
            },
            hops: vec![
                HopStat {
                    ttl: 1,
                    address: Some([10, 0, 0, 1].into()),
                    sent: 3,
                    received: 3,
                    loss_pct: 0.0,
                    rtt_min_ms: Some(0.5),
                    rtt_avg_ms: Some(0.7),
                    rtt_max_ms: Some(0.9),
                    jitter_ms: Some(0.1),
                    last_rtt_ms: Some(0.6),
                    enrichment: Some(HopEnrichment {
                        rdns: Some("gw.lan".into()),
                        asn: Some(4_200_000_000),
                        as_name: Some("Comcast".into()),
                        country: Some("US".into()),
                        lat: Some(37.7749),
                        lon: Some(-122.4194),
                        city: Some("San Francisco".into()),
                    }),
                },
                HopStat {
                    ttl: 2,
                    address: None,
                    sent: 3,
                    received: 0,
                    loss_pct: 100.0,
                    rtt_min_ms: None,
                    rtt_avg_ms: None,
                    rtt_max_ms: None,
                    jitter_ms: None,
                    last_rtt_ms: None,
                    enrichment: Some(HopEnrichment::default()),
                },
                HopStat {
                    ttl: 3,
                    address: Some([1, 1, 1, 1].into()),
                    sent: 3,
                    received: 2,
                    loss_pct: 33.3,
                    rtt_min_ms: Some(9.0),
                    rtt_avg_ms: Some(10.0),
                    rtt_max_ms: Some(11.0),
                    jitter_ms: None,
                    last_rtt_ms: Some(10.5),
                    enrichment: None,
                },
            ],
            destination_reached: true,
            failure: Some(ProbeFailure {
                kind: ProbeFailureKind::Timeout,
                message: "partial loss".into(),
            }),
        }
    }

    fn sparse_run(started: i64) -> ProbeRun {
        ProbeRun {
            target_id: "t1".into(),
            started_unix_ms: started,
            finished_unix_ms: started,
            resolved_address: None,
            protocol: ProbeProtocol::Icmp,
            mode: ProbeMode::Degraded,
            ping: PingSummary::default(),
            hops: Vec::new(),
            destination_reached: false,
            failure: None,
        }
    }

    #[tokio::test]
    async fn events_round_trip_with_incident_summaries_newest_first() {
        let temp = TempStore::open().await;
        let probes = StoreProbePersistence::new(temp.store.probes());
        let down = ReachabilityEvent::EndpointDown {
            target_id: "t1".into(),
            consecutive_failures: 3,
            blamed_hop: Some(uplink_proto::reachability::HopRef {
                ttl: 4,
                address: Some([10, 0, 0, 4].into()),
                enrichment: Some(HopEnrichment {
                    asn: Some(7922),
                    as_name: Some("Comcast".into()),
                    ..HopEnrichment::default()
                }),
            }),
            ts_unix_ms: 1_000,
        };
        let recovered = ReachabilityEvent::EndpointRecovered {
            target_id: "t1".into(),
            down_for_ms: 5_000,
            ts_unix_ms: 6_000,
        };
        let other = ReachabilityEvent::HopsSilentDestinationReachable {
            target_id: "t2".into(),
            ts_unix_ms: 3_000,
        };
        let changed = ReachabilityEvent::PathChanged {
            target_id: "t3".into(),
            baseline: vec![Some([10, 0, 0, 1].into()), None],
            observed: vec![Some([10, 0, 0, 2].into())],
            baseline_labels: vec![
                Some(uplink_proto::reachability::HopLabel {
                    rdns: Some("gw.lan".into()),
                    asn: Some(7922),
                    as_name: Some("Comcast".into()),
                    country: Some("US".into()),
                }),
                None,
            ],
            observed_labels: vec![None],
            ts_unix_ms: 4_000,
        };
        for event in [&down, &recovered, &other, &changed] {
            probes.record_event(event, "Home router").await.unwrap();
        }
        // A row written before labels existed.
        temp.store
            .probes()
            .record_event(uplink_store::repos::probes::ReachabilityEventRow {
                target_id: "t4".into(),
                ts_unix_ms: 500,
                kind: "path_changed".into(),
                summary: "old".into(),
                event_json: r#"{"PathChanged":{"target_id":"t4","baseline":["10.0.0.1"],"observed":["10.0.0.9"],"ts_unix_ms":500}}"#.into(),
            })
            .await
            .unwrap();

        let all = EventQuery::new(TimeRange::new(0, i64::MAX), 100);
        let record = |event: &ReachabilityEvent| ReachabilityEventRecord {
            event: event.clone(),
            summary: incident_summary_named(event, "Home router"),
        };
        let all_events = probes.query_events(None, all).await.unwrap();
        assert_eq!(
            all_events[..4],
            [
                record(&recovered),
                record(&changed),
                record(&other),
                record(&down)
            ]
        );
        match &all_events[4].event {
            ReachabilityEvent::PathChanged {
                baseline,
                baseline_labels,
                observed_labels,
                ..
            } => {
                assert_eq!(baseline.len(), 1);
                assert!(baseline_labels.is_empty() && observed_labels.is_empty());
            }
            other => panic!("unexpected legacy event {other:?}"),
        }
        let t1 = probes.query_events(Some("t1"), all).await.unwrap();
        assert_eq!(t1, vec![record(&recovered), record(&down)]);
        assert!(!t1[1].summary.is_empty());
        assert!(t1[1].summary.contains("Home router"));
    }

    #[tokio::test]
    async fn runs_round_trip_exactly_and_feed_latency_history() {
        let temp = TempStore::open().await;
        let probes = StoreProbePersistence::new(temp.store.probes());
        let udp = ProbeRun {
            protocol: ProbeProtocol::Udp { port: 53 },
            failure: Some(ProbeFailure {
                kind: ProbeFailureKind::ResolveFailed,
                message: "nxdomain".into(),
            }),
            ..sparse_run(3_000)
        };
        let other_target = ProbeRun {
            target_id: "t2".into(),
            ..full_run(4_000)
        };
        for run in [
            sparse_run(1_000),
            full_run(2_000),
            udp.clone(),
            other_target,
        ] {
            probes.record_run(&run).await.unwrap();
        }

        let all = EventQuery::new(TimeRange::new(0, i64::MAX), 100);
        assert_eq!(
            probes.query_runs("t1", all).await.unwrap(),
            vec![udp, full_run(2_000), sparse_run(1_000)]
        );
        let history = probes
            .latency_history("t1", HistoryQuery::new(TimeRange::new(0, 10_000), 100))
            .await
            .unwrap();
        assert_eq!(
            history,
            vec![SeriesPoint {
                ts_unix_ms: 2_000,
                value: 12.345_678_901_234_567
            }],
            "runs without an RTT are not charted as 0"
        );
    }
}
