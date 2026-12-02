use uplink_proto::installs::InstallEvent;

use super::calendar::{display_offset, format_date_time};
use super::precision::precision_name;
use super::source_labels::source_label;
use super::timeline::{event_kind_label, version_diff_for};
use crate::format::{ExportCell, ExportTable};

const HEADERS: [&str; 8] = [
    "Package",
    "Change",
    "From version",
    "To version",
    "Date and time",
    "Timestamp (unix ms)",
    "Time accuracy",
    "Detected by",
];

/// Export table for the timeline event list. Built from the events already loaded for the visible
/// range, so exporting never issues a separate query.
pub fn timeline_export_table<'a>(
    events: impl IntoIterator<Item = &'a InstallEvent>,
) -> ExportTable {
    ExportTable::from_rows(HEADERS, events, |event| {
        let diff = version_diff_for(event);
        vec![
            ExportCell::from(event.package.name.as_str()),
            ExportCell::from(event_kind_label(&event.kind)),
            ExportCell::from(diff.as_ref().map(|d| d.from.clone())),
            ExportCell::from(diff.map(|d| d.to)),
            ExportCell::from(format_date_time(event.ts_unix_ms, display_offset())),
            ExportCell::from(event.ts_unix_ms),
            ExportCell::from(precision_name(event.precision)),
            ExportCell::from(source_label(&event.detected_by)),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::{event, package};
    use uplink_proto::installs::{InstallEventKind, PackageRecord, TimestampPrecision};

    const TS: i64 = 1_700_000_000_000;

    fn events() -> Vec<InstallEvent> {
        vec![
            event(InstallEventKind::Installed, TS),
            InstallEvent {
                package: PackageRecord {
                    version: Some("2.0.0".into()),
                    ..package("Widget")
                },
                precision: TimestampPrecision::ApproximateAtStartup,
                ..event(
                    InstallEventKind::Updated {
                        from_version: Some("1.0.0".into()),
                    },
                    TS,
                )
            },
        ]
    }

    #[test]
    fn carries_every_event_into_rows() {
        let events = events();
        let table = timeline_export_table(&events);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1][2], ExportCell::Text("1.0.0".into()));
        assert_eq!(table.rows[1][3], ExportCell::Text("2.0.0".into()));
        assert_eq!(table.rows[0][2], ExportCell::Null);
        assert_eq!(table.rows[0][3], ExportCell::Null);
    }

    #[test]
    fn round_trips_through_csv() {
        let events = events();
        let table = timeline_export_table(&events);
        let parsed = ExportTable::parse_csv(&table.to_csv());
        assert_eq!(parsed[0], HEADERS);
        assert_eq!(parsed.len() - 1, table.rows.len());
        assert_eq!(parsed[2][1], "Updated");
        assert_eq!(parsed[2][2], "1.0.0");
        assert_eq!(parsed[2][6], "First noticed at startup");
        assert_eq!(parsed[2][4].len(), 19);
        assert_eq!(parsed[1][2], "");
        assert_eq!(parsed[1][3], "");
    }

    #[test]
    fn round_trips_through_json() {
        let events = events();
        let value: serde_json::Value =
            serde_json::from_str(&timeline_export_table(&events).to_json()).unwrap();
        let rows = value.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0]["From version"].is_null());
        assert_eq!(rows[1]["From version"], "1.0.0");
    }

    #[test]
    fn guards_formula_like_package_names() {
        let events = [InstallEvent {
            package: package("-2+3+cmd"),
            ..event(InstallEventKind::Installed, TS)
        }];
        let parsed = ExportTable::parse_csv(&timeline_export_table(&events).to_csv());
        assert_eq!(parsed[1][0], "'-2+3+cmd");
    }
}
