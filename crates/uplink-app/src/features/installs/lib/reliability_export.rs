use uplink_proto::installs::ReliabilityEvent;

use super::calendar::{display_offset, format_date_time};
use super::reliability_actions::{display_path, PATH_DETAIL_KEYS};
use super::reliability_labels::reliability_kind_label;
use crate::format::{ExportCell, ExportTable};

const HEADERS: [&str; 8] = [
    "Time",
    "Kind",
    "Application",
    "Version",
    "Path",
    "Source",
    "Message",
    "Details",
];

/// `key: value` pairs joined by `; ` in key order, so the same record always flattens identically.
pub fn flatten_details(event: &ReliabilityEvent) -> String {
    event
        .details
        .iter()
        .map(|(key, value)| {
            if PATH_DETAIL_KEYS.contains(&key.as_str()) {
                format!("{key}: {}", display_path(value))
            } else {
                format!("{key}: {value}")
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Export table for the reliability list. Built from the records already loaded and filtered, so
/// exporting never issues a separate query.
pub fn reliability_export_table<'a>(
    events: impl IntoIterator<Item = &'a ReliabilityEvent>,
) -> ExportTable {
    ExportTable::from_rows(HEADERS, events, |event| {
        vec![
            ExportCell::from(format_date_time(event.ts_unix_ms, display_offset())),
            ExportCell::from(reliability_kind_label(event.kind)),
            ExportCell::from(event.app_name.as_str()),
            ExportCell::from(event.app_version.clone()),
            ExportCell::from(event.exe_path.as_deref().map(display_path)),
            ExportCell::from(event.provider.as_str()),
            ExportCell::from(event.message.clone()),
            ExportCell::from(flatten_details(event)),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::reliability;

    fn record() -> ReliabilityEvent {
        let mut event = reliability(1_700_000_000_000);
        event.message = Some("boom".into());
        event.details = [
            ("Module".to_owned(), "ntdll.dll".to_owned()),
            ("Exception code".to_owned(), "0xc0000005".to_owned()),
        ]
        .into();
        event
    }

    #[test]
    fn has_a_header_and_one_row_per_record() {
        let events = [record(), reliability(0)];
        let table = reliability_export_table(&events);
        assert_eq!(table.columns, HEADERS);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0].len(), HEADERS.len());
    }

    #[test]
    fn paths_export_without_the_verbatim_prefix() {
        let mut event = record();
        event.exe_path = Some(r"\\?\C:\Apps\w.exe".into());
        event
            .details
            .insert("Report path".into(), r"\\?\C:\WER\r.wer".into());
        let table = reliability_export_table([&event]);
        assert_eq!(table.rows[0][4], ExportCell::from(r"C:\Apps\w.exe"));
        assert!(flatten_details(&event).contains(r"Report path: C:\WER\r.wer"));
        assert_eq!(event.details["Report path"], r"\\?\C:\WER\r.wer");
    }

    #[test]
    fn details_flatten_in_key_order() {
        assert_eq!(
            flatten_details(&record()),
            "Exception code: 0xc0000005; Module: ntdll.dll"
        );
        assert_eq!(flatten_details(&reliability(0)), "");
    }

    #[test]
    fn missing_optional_fields_export_as_empty() {
        let table = reliability_export_table(&[reliability(0)]);
        assert_eq!(table.rows[0][3], ExportCell::Null);
        assert_eq!(table.rows[0][4], ExportCell::Null);
        assert_eq!(table.rows[0][6], ExportCell::Null);
    }

    #[test]
    fn round_trips_through_csv() {
        let parsed = ExportTable::parse_csv(&reliability_export_table(&[record()]).to_csv());
        assert_eq!(parsed[0], HEADERS);
        assert_eq!(parsed[1][1], "Crash");
        assert_eq!(
            parsed[1][7],
            "Exception code: 0xc0000005; Module: ntdll.dll"
        );
    }
}
