//! Agent-rendered incident reports: the command naming one incident, and the file it saves to.
//!
//! The document is built by the agent from its own stored observations, so a shared report
//! always matches what the agent recorded; the app supplies the incident's identity and the
//! format, never its content.

use uplink_proto::reachability::{Command, IncidentReportDoc, ReadCommand, ReportFormat};

use super::incident_events::EventKey;

/// The formats the incident log offers, in the order it renders them.
pub const REPORT_FORMATS: [ReportFormat; 2] = [ReportFormat::Html, ReportFormat::Pdf];

pub fn report_format_label(format: ReportFormat) -> &'static str {
    match format {
        ReportFormat::Html => "HTML",
        ReportFormat::Pdf => "PDF",
    }
}

/// The report command for one incident, named by the same (target, kind, timestamp) triple the
/// incident log keys its rows by.
pub fn report_command(key: &EventKey, format: ReportFormat) -> Command {
    Command::Read(ReadCommand::IncidentReport {
        target_id: key.target_id.clone(),
        kind: key.kind,
        ts_unix_ms: key.ts_unix_ms,
        format,
    })
}

/// What the save dialog writes: the agent's file name (the agent sanitises it; the app never
/// builds one from a target id) and the document bytes exactly as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportFile {
    pub file_name: String,
    pub filter_label: &'static str,
    pub extension: &'static str,
    pub bytes: Vec<u8>,
}

impl From<IncidentReportDoc> for ReportFile {
    fn from(doc: IncidentReportDoc) -> Self {
        Self {
            file_name: doc.file_name,
            filter_label: report_format_label(doc.format),
            extension: doc.format.extension(),
            bytes: doc.bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_proto::reachability::ReachabilityEventKind;

    use super::*;

    const TS: i64 = 1_700_000_000_000;

    fn key() -> EventKey {
        EventKey {
            kind: ReachabilityEventKind::EndpointDown,
            target_id: "t-1".into(),
            ts_unix_ms: TS,
        }
    }

    #[test]
    fn offers_both_formats_html_first() {
        assert_eq!(REPORT_FORMATS, [ReportFormat::Html, ReportFormat::Pdf]);
    }

    #[test]
    fn asks_the_agent_for_the_incident_named_by_the_row_in_the_requested_format() {
        let command = serde_json::to_value(report_command(&key(), ReportFormat::Pdf)).unwrap();
        assert_eq!(
            command,
            json!({
                "Read": {
                    "IncidentReport": {
                        "target_id": "t-1",
                        "kind": "EndpointDown",
                        "ts_unix_ms": TS,
                        "format": "Pdf",
                    }
                }
            })
        );
    }

    #[test]
    fn saves_under_the_agent_file_name_with_the_bytes_unaltered() {
        // A PDF's first bytes plus two above 0x7F, which a text round trip would re-encode.
        let bytes = vec![0x25, 0x50, 0x44, 0x46, 0x80, 0xff];
        let file = ReportFile::from(IncidentReportDoc {
            format: ReportFormat::Pdf,
            file_name: "incident-t-1-EndpointDown-1700000000000.pdf".into(),
            media_type: "application/pdf".into(),
            bytes: bytes.clone(),
        });
        assert_eq!(
            file.file_name,
            "incident-t-1-EndpointDown-1700000000000.pdf"
        );
        assert_eq!(file.extension, "pdf");
        assert_eq!(file.bytes, bytes);
    }
}
