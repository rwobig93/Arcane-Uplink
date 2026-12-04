use uplink_proto::installs::PackageRecord;

use super::calendar::{display_offset, format_date_time};
use super::inventory_filter::effective_install_date;
use super::size::is_approximate_size;
use super::source_labels::source_label;
use crate::format::{ExportCell, ExportTable};

const HEADERS: [&str; 9] = [
    "Name",
    "Version",
    "Publisher",
    "Source",
    "Installed on",
    "Installed at (unix ms)",
    "Size (bytes)",
    "Approximate size",
    "Date is first noticed",
];

/// Export table for the inventory tab. Built from the records the caller already filtered, so an
/// export always reflects the active filters. Unknown values stay empty/null, never `0`.
pub fn inventory_export_table<'a>(
    records: impl IntoIterator<Item = &'a PackageRecord>,
) -> ExportTable {
    ExportTable::from_rows(HEADERS, records, |record| {
        let date = effective_install_date(record);
        vec![
            ExportCell::from(record.name.as_str()),
            ExportCell::from(record.version.clone()),
            ExportCell::from(record.publisher.clone()),
            ExportCell::from(source_label(&record.source)),
            ExportCell::from(date.map(|(ts, _)| format_date_time(ts, display_offset()))),
            ExportCell::from(date.map(|(ts, _)| ts)),
            ExportCell::from(record.size_bytes),
            ExportCell::from(is_approximate_size(record)),
            ExportCell::from(date.map(|(_, noticed)| noticed)),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::package;
    use uplink_proto::installs::{PackageKey, PackageSourceKind};

    fn record(key: &str, f: impl FnOnce(&mut PackageRecord)) -> PackageRecord {
        let mut record = PackageRecord {
            key: PackageKey(key.into()),
            name: "Widget, Deluxe".into(),
            publisher: Some("Acme \"Inc\"".into()),
            source: PackageSourceKind::Flatpak,
            installed_at_unix_ms: Some(1_700_000_000_000),
            size_bytes: Some(2048),
            ..package("pkg")
        };
        f(&mut record);
        record
    }

    fn records() -> Vec<PackageRecord> {
        vec![
            record("a", |_| {}),
            record("b", |r| {
                r.source = PackageSourceKind::Winget;
                r.size_bytes = None;
            }),
        ]
    }

    #[test]
    fn carries_every_record_into_rows() {
        let records = records();
        let table = inventory_export_table(&records);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][7], ExportCell::Bool(true));
        assert_eq!(table.rows[1][6], ExportCell::Null);
    }

    #[test]
    fn first_noticed_fills_a_missing_install_date_and_is_flagged() {
        let records = [
            record("a", |_| {}),
            record("b", |r| {
                r.installed_at_unix_ms = None;
                r.first_noticed_unix_ms = Some(1_600_000_000_000);
            }),
            record("c", |r| r.installed_at_unix_ms = None),
        ];
        let table = inventory_export_table(&records);
        assert_eq!(table.rows[0][8], ExportCell::Bool(false));
        assert_eq!(table.rows[1][8], ExportCell::Bool(true));
        assert_eq!(
            table.rows[1][5],
            ExportCell::from(Some(1_600_000_000_000_i64))
        );
        assert_eq!(table.rows[2][4], ExportCell::Null);
        assert_eq!(table.rows[2][8], ExportCell::Null);
    }

    #[test]
    fn round_trips_through_csv() {
        let records = records();
        let table = inventory_export_table(&records);
        let parsed = ExportTable::parse_csv(&table.to_csv());
        assert_eq!(parsed[0], HEADERS);
        assert_eq!(parsed.len() - 1, table.rows.len());
        assert_eq!(parsed[1][0], records[0].name);
        assert_eq!(parsed[1][2], "Acme \"Inc\"");
        assert_eq!(parsed[1][7], "true");
        assert_eq!(parsed[2][6], "");
        assert_eq!(parsed[1][4].len(), 19);
    }

    #[test]
    fn round_trips_through_json_with_null_for_unknown_size() {
        let records = records();
        let value: serde_json::Value =
            serde_json::from_str(&inventory_export_table(&records).to_json()).unwrap();
        let rows = value.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["Size (bytes)"], 2048);
        assert!(rows[1]["Size (bytes)"].is_null());
    }

    #[test]
    fn guards_formula_like_names() {
        let records = [record("x", |r| r.name = "=cmd|' /c calc'!A0".into())];
        let parsed = ExportTable::parse_csv(&inventory_export_table(&records).to_csv());
        assert_eq!(parsed[1][0], "'=cmd|' /c calc'!A0");
    }
}
