//! Domain row shaping for the reachability CSV/JSON exports. The dialect itself (quoting, CRLF,
//! unknown as empty/null, formula guard) is `format::export`'s and tested there.

use std::collections::BTreeMap;

use time::OffsetDateTime;
use uplink_proto::query::{SeriesPoint, UnixMs};
use uplink_proto::reachability::{
    AddressFamily, CheckKind, HopRef, ProbeProtocol, ReachabilityEvent, ServiceCheck, TargetStatus,
};

use super::incident_detail::IncidentOutcome;
use super::incident_events::{blamed_hop_of, event_kind_of};
use super::incident_list::IncidentRow;
use crate::format::{ExportCell, ExportTable};

fn protocol_of(protocol: ProbeProtocol) -> String {
    match protocol {
        ProbeProtocol::Icmp => "ICMP".into(),
        ProbeProtocol::Tcp { port } => format!("TCP {port}"),
        ProbeProtocol::Udp { port } => format!("UDP {port}"),
    }
}

fn family_of(family: AddressFamily) -> &'static str {
    match family {
        AddressFamily::Any => "Any",
        AddressFamily::PreferV4 => "Prefer IPv4",
        AddressFamily::PreferV6 => "Prefer IPv6",
        AddressFamily::V4Only => "IPv4 only",
        AddressFamily::V6Only => "IPv6 only",
    }
}

fn check_kind_of(check: &ServiceCheck) -> &'static str {
    match check.kind {
        CheckKind::Http { .. } => "HTTP",
        CheckKind::Tls { .. } => "TLS certificate",
        CheckKind::Dns { .. } => "DNS",
        CheckKind::TcpPort { .. } => "TCP port",
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`, the same shape as a JavaScript `toISOString`.
pub fn iso_timestamp(ms: UnixMs) -> String {
    match OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000) {
        Ok(t) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second(),
            t.millisecond()
        ),
        Err(_) => String::new(),
    }
}

/// Configured targets, including any service check.
pub fn targets_table(statuses: &[TargetStatus]) -> ExportTable {
    ExportTable::from_rows(
        [
            "id",
            "name",
            "host",
            "protocol",
            "family",
            "enabled",
            "check_kind",
            "conditions",
        ],
        statuses,
        |status| {
            let target = &status.target;
            vec![
                target.id.as_str().into(),
                target.name.as_str().into(),
                target.host.as_str().into(),
                protocol_of(target.protocol).into(),
                family_of(target.family).into(),
                target.enabled.into(),
                target.check.as_ref().map(check_kind_of).into(),
                target
                    .check
                    .as_ref()
                    .map(|c| c.conditions.join("; "))
                    .into(),
            ]
        },
    )
}

/// Incident log. The text is the agent-built `summary` verbatim, so an exported log and the
/// alerts centre always read the same. The cause columns come from the event itself and are
/// empty when it names no hop or the hop has no recorded operator.
pub fn incidents_table(rows: &[IncidentRow<'_>]) -> ExportTable {
    ExportTable::from_rows(
        [
            "kind",
            "ts_unix_ms",
            "timestamp",
            "summary",
            "likely_cause_hop",
            "likely_cause_operator",
            "outcome",
            "duration_ms",
        ],
        rows,
        |row| {
            let record = row.record;
            let ts = record.event.ts_unix_ms();
            let cause = blamed_hop_of(&record.event);
            vec![
                event_kind_of(&record.event).into(),
                ts.into(),
                iso_timestamp(ts).into(),
                record.summary.as_str().into(),
                cause.map(cause_hop_label).into(),
                cause.and_then(cause_operator).into(),
                outcome_label(row.outcome).into(),
                outcome_duration_ms(row).into(),
            ]
        },
    )
}

fn cause_hop_label(hop: &HopRef) -> String {
    match hop.address {
        Some(address) => format!("{} ({address})", hop.ttl),
        None => hop.ttl.to_string(),
    }
}

fn cause_operator(hop: &HopRef) -> Option<String> {
    let enrichment = hop.enrichment.as_ref()?;
    match (&enrichment.as_name, enrichment.asn) {
        (Some(name), _) => Some(name.clone()),
        (None, Some(asn)) => Some(format!("AS{asn}")),
        (None, None) => None,
    }
}

fn outcome_label(outcome: IncidentOutcome) -> Option<&'static str> {
    match outcome {
        IncidentOutcome::Ongoing => Some("Open"),
        IncidentOutcome::Resolved { .. } => Some("Resolved"),
        IncidentOutcome::NotAnOutage => None,
    }
}

/// How long the target was down, from the recovery that ended the outage or the recovery itself.
fn outcome_duration_ms(row: &IncidentRow<'_>) -> Option<u64> {
    match (row.outcome, &row.record.event) {
        (IncidentOutcome::Resolved { down_for_ms, .. }, _) => Some(down_for_ms),
        (_, ReachabilityEvent::EndpointRecovered { down_for_ms, .. }) => Some(*down_for_ms),
        _ => None,
    }
}

/// One named series of a time-series export.
#[derive(Debug, Clone, Copy)]
pub struct NamedSeries<'a> {
    pub label: &'a str,
    pub points: &'a [SeriesPoint],
}

/// Several series merged on their timestamp, one column each. A series with no sample at a
/// timestamp exports an empty cell, never a zero: a missing sample is unknown.
pub fn time_series_table(series: &[NamedSeries<'_>]) -> ExportTable {
    let mut by_timestamp: BTreeMap<UnixMs, Vec<Option<f64>>> = BTreeMap::new();
    for (column, named) in series.iter().enumerate() {
        for point in named.points {
            by_timestamp
                .entry(point.ts_unix_ms)
                .or_insert_with(|| vec![None; series.len()])[column] = Some(point.value);
        }
    }
    let mut columns = vec!["ts_unix_ms".to_owned(), "timestamp".to_owned()];
    columns.extend(series.iter().map(|s| s.label.to_owned()));
    let mut table = ExportTable::new(columns);
    for (ts, values) in by_timestamp {
        let mut row: Vec<ExportCell> = vec![ts.into(), iso_timestamp(ts).into()];
        row.extend(values.into_iter().map(ExportCell::from));
        table.push(row);
    }
    table
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use uplink_proto::reachability::{
        HopEnrichment, HttpMethod, ReachabilityEventRecord, TargetState,
    };

    use super::super::incident_list::{visible_incidents, IncidentFilter, IncidentScope};
    use super::super::target_form::TargetFormValues;
    use super::*;

    fn status(check: Option<ServiceCheck>) -> TargetStatus {
        let mut target = TargetFormValues {
            name: "Example".into(),
            host: "example.com".into(),
            ..TargetFormValues::empty()
        }
        .to_target();
        target.id = "t-1".into();
        target.check = check;
        TargetStatus {
            target,
            state: TargetState::Unknown,
            consecutive_failures: 0,
            last_run: None,
        }
    }

    fn record(event: ReachabilityEvent, summary: &str) -> ReachabilityEventRecord {
        ReachabilityEventRecord {
            event,
            summary: summary.into(),
        }
    }

    fn json(table: &ExportTable) -> Vec<Value> {
        serde_json::from_str::<Vec<Value>>(&table.to_json()).unwrap()
    }

    #[test]
    fn round_trips_an_event_table_through_csv_and_json() {
        let records = [
            record(
                ReachabilityEvent::EndpointDown {
                    target_id: "t-1".into(),
                    consecutive_failures: 3,
                    blamed_hop: Some(HopRef {
                        ttl: 3,
                        address: Some("203.0.113.3".parse().unwrap()),
                        enrichment: Some(HopEnrichment {
                            rdns: None,
                            asn: Some(64500),
                            as_name: Some("Example Transit".into()),
                            country: None,
                            lat: None,
                            lon: None,
                            city: None,
                        }),
                    }),
                    ts_unix_ms: 1_700_000_000_000,
                },
                "loss begins at hop 3 (AS64500, Example)",
            ),
            record(
                ReachabilityEvent::EndpointRecovered {
                    target_id: "t-1".into(),
                    down_for_ms: 60_000,
                    ts_unix_ms: 1_700_000_060_000,
                },
                "recovered, summary with, a comma",
            ),
        ];
        let mut filter = IncidentFilter::default();
        filter.set_scope(IncidentScope::WithRecoveries);
        let rows = visible_incidents(&records, &filter);
        let table = incidents_table(&rows);

        let parsed = ExportTable::parse_csv(&table.to_csv());
        assert_eq!(parsed.len(), records.len() + 1);
        assert_eq!(
            parsed[0],
            [
                "kind",
                "ts_unix_ms",
                "timestamp",
                "summary",
                "likely_cause_hop",
                "likely_cause_operator",
                "outcome",
                "duration_ms"
            ]
        );
        assert_eq!(parsed[1][0], "Target went down");
        assert_eq!(parsed[1][3], records[0].summary);
        assert_eq!(parsed[1][4], "3 (203.0.113.3)");
        assert_eq!(parsed[1][5], "Example Transit");
        assert_eq!(parsed[1][6], "Resolved");
        assert_eq!(parsed[1][7], "60000");
        assert_eq!(parsed[2][0], "Target recovered");
        assert_eq!(parsed[2][3], records[1].summary);
        assert_eq!(parsed[2][4], "", "a recovery names no cause");
        assert_eq!(parsed[2][6], "", "a recovery is not an outage");
        assert_eq!(parsed[2][7], "60000");

        let rows = json(&table);
        assert_eq!(rows.len(), records.len());
        let summaries: Vec<_> = rows
            .iter()
            .map(|r| r["summary"].as_str().unwrap())
            .collect();
        assert_eq!(
            summaries,
            [records[0].summary.as_str(), records[1].summary.as_str()]
        );
    }

    #[test]
    fn round_trips_a_time_series_table_keeping_missing_samples_empty() {
        let rtt = [
            SeriesPoint {
                ts_unix_ms: 1_000,
                value: 12.5,
            },
            SeriesPoint {
                ts_unix_ms: 2_000,
                value: 13.0,
            },
        ];
        let loss = [SeriesPoint {
            ts_unix_ms: 2_000,
            value: 50.0,
        }];
        let table = time_series_table(&[
            NamedSeries {
                label: "rtt_ms",
                points: &rtt,
            },
            NamedSeries {
                label: "loss_pct",
                points: &loss,
            },
        ]);

        let parsed = ExportTable::parse_csv(&table.to_csv());
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], ["ts_unix_ms", "timestamp", "rtt_ms", "loss_pct"]);
        // 1000 has no loss sample: empty, not "0".
        assert_eq!(parsed[1], ["1000", "1970-01-01T00:00:01.000Z", "12.5", ""]);
        assert_eq!(parsed[2], ["2000", "1970-01-01T00:00:02.000Z", "13", "50"]);

        let rows = json(&table);
        assert!(rows[0]["loss_pct"].is_null());
        assert_eq!(rows[1]["loss_pct"].as_f64(), Some(50.0));
    }

    #[test]
    fn round_trips_the_targets_table_including_the_service_check() {
        let with_check = status(Some(ServiceCheck {
            kind: CheckKind::Http {
                url: "https://example.com/health".into(),
                method: HttpMethod::Get,
            },
            conditions: vec!["[STATUS] == 200".into(), "[RESPONSE_TIME] < 500ms".into()],
            allow_private_networks: false,
            allow_plaintext_http: false,
            url_set: false,
        }));
        let table = targets_table(&[status(None), with_check]);
        let parsed = ExportTable::parse_csv(&table.to_csv());

        assert_eq!(
            parsed[0],
            [
                "id",
                "name",
                "host",
                "protocol",
                "family",
                "enabled",
                "check_kind",
                "conditions"
            ]
        );
        // A probe-only target has no check: empty cells, not "None".
        assert_eq!(parsed[1][6], "");
        assert_eq!(parsed[1][7], "");
        assert_eq!(parsed[2][6], "HTTP");
        assert_eq!(parsed[2][7], "[STATUS] == 200; [RESPONSE_TIME] < 500ms");
        assert_eq!(parsed[1][3], "ICMP");

        let rows = json(&table);
        assert!(rows[0]["check_kind"].is_null());
        assert_eq!(rows[1]["check_kind"].as_str(), Some("HTTP"));
    }

    #[test]
    fn formats_iso_timestamps_with_milliseconds() {
        assert_eq!(iso_timestamp(1_500), "1970-01-01T00:00:01.500Z");
        assert_eq!(iso_timestamp(1_700_000_000_000), "2023-11-14T22:13:20.000Z");
    }
}
