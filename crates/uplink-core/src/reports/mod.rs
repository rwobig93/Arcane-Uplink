//! Shareable incident reports (item 5-2 step 10, PDF added by item 5-4 step 5).
//!
//! An [`IncidentReport`] renders one reachability incident as a
//! self-contained HTML document: the hop table plus a **static** inline SVG
//! snapshot of the path. Static is the requirement - a report is meant to be
//! read outside the running app, so nothing here embeds the interactive React
//! path graph or loads anything over the network.
//!
//! [`IncidentReport::to_pdf`] renders the same model - not the HTML string -
//! through [`PdfDocument`], so the two formats cannot drift apart. The PDF
//! carries no path snapshot: the blamed hop is marked on its table row, and
//! the incident summary names it.
//!
//! Rendering is deterministic: the same report always produces the same
//! bytes. There is no generation timestamp, no map iteration and every number
//! is formatted to a fixed precision, so two runs over the same incident are
//! byte-identical and a report can be diffed or checksummed.
//!
//! The types here are deliberately neutral (plain strings and numbers) rather
//! than `uplink-proto` types: every crate depends on `uplink-core`, so it must
//! not depend on the protocol crate. Callers map their own types in.

mod pdf;

use std::fmt::Write as _;

use thiserror::Error;

use crate::export::{Cell, ExportError, ExportRow, ExportTable};

pub use pdf::{Face, PdfDocument};

/// Why a report could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReportError {
    #[error("hop table: {0}")]
    Table(#[from] ExportError),
}

/// One hop of the incident's path.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReportHop {
    pub ttl: u8,
    /// `None` when the hop never replied.
    pub address: Option<String>,
    pub asn: Option<u32>,
    pub as_name: Option<String>,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: Option<f64>,
    pub rtt_avg_ms: Option<f64>,
    /// The hop blamed for the incident, if localisation named one.
    pub blamed: bool,
}

impl ReportHop {
    /// "AS7922 Comcast", falling back to the address, then "no reply".
    pub fn operator(&self) -> String {
        let mut parts = Vec::new();
        if let Some(asn) = self.asn {
            parts.push(format!("AS{asn}"));
        }
        if let Some(name) = &self.as_name {
            parts.push(name.clone());
        }
        if parts.is_empty() {
            return self
                .address
                .clone()
                .unwrap_or_else(|| "no reply".to_string());
        }
        parts.join(" ")
    }
}

impl ExportRow for ReportHop {
    fn headers() -> Vec<String> {
        vec![
            "Hop".into(),
            "Address".into(),
            "Operator".into(),
            "Sent".into(),
            "Received".into(),
            "Loss %".into(),
            "Avg RTT (ms)".into(),
        ]
    }

    fn cells(&self) -> Vec<Cell> {
        vec![
            Cell::Int(i64::from(self.ttl)),
            self.address.clone().into(),
            Cell::Text(self.operator()),
            self.sent.into(),
            self.received.into(),
            self.loss_pct.into(),
            self.rtt_avg_ms.into(),
        ]
    }
}

/// One incident, ready to render.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IncidentReport {
    pub target_id: String,
    pub target_name: String,
    /// Event kind, e.g. `EndpointDown`.
    pub kind: String,
    /// The one-line incident summary the reachability engine produced.
    pub summary: String,
    pub occurred_unix_ms: i64,
    pub hops: Vec<ReportHop>,
}

impl IncidentReport {
    /// The hop table, reusing the shared export utility so the same data can
    /// be written as CSV or JSON without a second implementation.
    pub fn hop_table(&self) -> ExportTable {
        ExportTable::from_rows(self.hops.iter().cloned()).unwrap_or_default()
    }

    /// A static path snapshot: one node per hop, the blamed hop marked.
    pub fn path_svg(&self) -> String {
        const STEP: usize = 120;
        const RADIUS: usize = 18;
        const MARGIN: usize = 30;
        let width = MARGIN * 2 + STEP * self.hops.len().max(1);
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} 150\" width=\"{width}\" height=\"150\" role=\"img\" aria-label=\"Path snapshot\">"
        );
        for (index, hop) in self.hops.iter().enumerate() {
            let cx = MARGIN + RADIUS + index * STEP;
            if index > 0 {
                let previous = cx - STEP + RADIUS;
                let _ = write!(
                    svg,
                    "<line x1=\"{previous}\" y1=\"60\" x2=\"{}\" y2=\"60\" stroke=\"#94a3b8\" stroke-width=\"2\" />",
                    cx - RADIUS
                );
            }
            let (fill, stroke) = if hop.blamed {
                ("#fee2e2", "#dc2626")
            } else if hop.received == 0 {
                ("#f1f5f9", "#94a3b8")
            } else {
                ("#ecfdf5", "#059669")
            };
            let _ = write!(
                svg,
                "<circle cx=\"{cx}\" cy=\"60\" r=\"{RADIUS}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"2\" />\
                 <text x=\"{cx}\" y=\"65\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"13\" fill=\"#0f172a\">{}</text>\
                 <text x=\"{cx}\" y=\"100\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"11\" fill=\"#475569\">{}</text>",
                hop.ttl,
                escape(&hop.operator())
            );
        }
        svg.push_str("</svg>");
        svg
    }

    /// A self-contained HTML document. Deterministic for a given report.
    pub fn to_html(&self) -> String {
        let table = self.hop_table();
        let mut rows = String::new();
        for (index, row) in table.rows().iter().enumerate() {
            let blamed = self.hops.get(index).is_some_and(|hop| hop.blamed);
            let class = if blamed { " class=\"blamed\"" } else { "" };
            rows.push_str(&format!("<tr{class}>"));
            for cell in row {
                let _ = write!(rows, "<td>{}</td>", escape(&render(cell)));
            }
            rows.push_str("</tr>");
        }
        let headers: String = table
            .headers()
            .iter()
            .map(|header| format!("<th>{}</th>", escape(header)))
            .collect();
        let title = format!("{} - {}", self.target_name, self.kind);

        format!(
            "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\" />\n\
<title>{title}</title>\n\
<style>\n\
body{{font-family:sans-serif;margin:2rem;color:#0f172a}}\n\
h1{{font-size:1.25rem;margin:0 0 .25rem}}\n\
p.summary{{margin:0 0 1.5rem;color:#334155}}\n\
dl{{display:grid;grid-template-columns:auto 1fr;gap:.25rem 1rem;margin:0 0 1.5rem}}\n\
dt{{color:#64748b}}\n\
dd{{margin:0}}\n\
table{{border-collapse:collapse;width:100%}}\n\
th,td{{border:1px solid #cbd5e1;padding:.4rem .6rem;text-align:left;font-size:.9rem}}\n\
th{{background:#f1f5f9}}\n\
tr.blamed td{{background:#fee2e2;font-weight:600}}\n\
figure{{margin:0 0 1.5rem;overflow-x:auto}}\n\
</style>\n\
</head>\n\
<body>\n\
<h1>{title}</h1>\n\
<p class=\"summary\">{summary}</p>\n\
<dl><dt>Target</dt><dd>{target_id}</dd><dt>Occurred</dt><dd>{occurred}</dd></dl>\n\
<figure>{svg}</figure>\n\
<table><thead><tr>{headers}</tr></thead><tbody>{rows}</tbody></table>\n\
</body>\n\
</html>\n",
            title = escape(&title),
            summary = escape(&self.summary),
            target_id = escape(&self.target_id),
            occurred = escape(&format_unix_ms(self.occurred_unix_ms)),
            svg = self.path_svg(),
            headers = headers,
            rows = rows,
        )
    }
}

impl IncidentReport {
    /// The same report as a deterministic, paginated PDF document.
    pub fn to_pdf(&self) -> Result<Vec<u8>, ReportError> {
        let table = ExportTable::from_rows(self.hops.iter().cloned())?;
        let rows: Vec<Vec<String>> = table
            .rows()
            .iter()
            .map(|row| row.iter().map(render).collect())
            .collect();
        let blamed: Vec<bool> = self.hops.iter().map(|hop| hop.blamed).collect();
        let title = format!("{} - {}", self.target_name, self.kind);

        let mut document = PdfDocument::new(title.clone());
        document.heading(&title);
        document.paragraph(&self.summary);
        document.blank();
        document.paragraph(&format!("Target:   {}", self.target_id));
        document.paragraph(&format!(
            "Occurred: {}",
            format_unix_ms(self.occurred_unix_ms)
        ));
        document.blank();
        document.table(table.headers(), &rows, &blamed);
        Ok(document.render())
    }
}

/// Fixed-precision rendering so the same data is always the same bytes.
fn render(cell: &Cell) -> String {
    match cell {
        Cell::Empty => "-".to_string(),
        Cell::Float(value) => format!("{value:.2}"),
        other => other.as_text(),
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// `1970-01-01T00:00:00Z`. Formatted by hand so no locale or format-feature
/// difference can change the bytes.
fn format_unix_ms(unix_ms: i64) -> String {
    let seconds = unix_ms.div_euclid(1_000);
    match time::OffsetDateTime::from_unix_timestamp(seconds) {
        Ok(moment) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            moment.year(),
            u8::from(moment.month()),
            moment.day(),
            moment.hour(),
            moment.minute(),
            moment.second()
        ),
        Err(_) => "unknown".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> IncidentReport {
        IncidentReport {
            target_id: "t1".into(),
            target_name: "api & web <prod>".into(),
            kind: "EndpointDown".into(),
            summary: "t1 unreachable after 3 failed runs; loss begins at hop 2 (AS7922, Comcast)"
                .into(),
            occurred_unix_ms: 1_700_000_000_000,
            hops: vec![
                ReportHop {
                    ttl: 1,
                    address: Some("192.0.2.1".into()),
                    asn: Some(64500),
                    as_name: Some("Example Transit".into()),
                    sent: 3,
                    received: 3,
                    loss_pct: Some(0.0),
                    rtt_avg_ms: Some(1.234_5),
                    blamed: false,
                },
                ReportHop {
                    ttl: 2,
                    address: None,
                    sent: 3,
                    received: 0,
                    loss_pct: Some(100.0),
                    blamed: true,
                    ..ReportHop::default()
                },
            ],
        }
    }

    #[test]
    fn rendering_is_byte_identical_for_the_same_incident() {
        let first = report().to_html();
        assert_eq!(first, report().to_html());
        assert_eq!(report().path_svg(), report().path_svg());
        // Nothing time-of-generation dependent leaked in.
        assert!(first.contains("2023-11-14T22:13:20Z"));
    }

    #[test]
    fn the_hop_table_reuses_the_shared_export_utility() {
        let table = report().hop_table();
        assert_eq!(table.row_count(), 2);
        assert_eq!(table.headers()[0], "Hop");
        assert_eq!(
            table.value(0, "Operator").map(Cell::as_text),
            Some("AS64500 Example Transit".to_string())
        );
        // A silent hop keeps unknown fields empty, never 0.
        assert_eq!(table.value(1, "Address"), Some(&Cell::Empty));
        assert_eq!(table.value(1, "Avg RTT (ms)"), Some(&Cell::Empty));
        // The same rows can go straight to CSV/JSON.
        assert!(table.to_csv().starts_with("Hop,Address,Operator"));
    }

    #[test]
    fn html_escapes_every_field_and_marks_the_blamed_hop() {
        let html = report().to_html();
        assert!(html.contains("api &amp; web &lt;prod&gt;"));
        assert!(
            !html.contains("<prod>"),
            "raw angle brackets must not survive escaping"
        );
        assert!(html.contains("<tr class=\"blamed\">"));
        assert!(html.contains("no reply"), "a silent hop is labelled");
        assert!(html.contains("-</td>"), "unknown cells render as a dash");
        assert!(html.starts_with("<!DOCTYPE html>"));
        // Shareable means self-contained: no external stylesheet, script or
        // image may be referenced.
        assert!(
            !html.contains("src=") && !html.contains("href="),
            "a report must embed everything it needs"
        );
    }

    #[test]
    fn the_snapshot_is_static_inline_svg_with_one_node_per_hop() {
        let svg = report().path_svg();
        assert_eq!(svg.matches("<circle").count(), 2);
        assert_eq!(svg.matches("<line").count(), 1, "hops are chained");
        assert!(svg.starts_with("<svg xmlns="));
        // The SVG namespace URI is an identifier, never fetched, so drop it
        // before asserting the snapshot pulls in nothing external.
        let without_namespace = svg.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
        assert!(
            !without_namespace.contains("script")
                && !without_namespace.contains("http")
                && !without_namespace.contains("src=")
                && !without_namespace.contains("href="),
            "a report must not script or fetch anything"
        );
        // The blamed hop is visually distinct.
        assert!(svg.contains("#dc2626"));
    }

    #[test]
    fn an_incident_without_a_trace_still_renders() {
        let bare = IncidentReport {
            hops: Vec::new(),
            ..report()
        };
        let html = bare.to_html();
        assert!(html.contains("<tbody></tbody>"));
        assert!(bare.path_svg().contains("</svg>"));
        assert_eq!(bare.hop_table().row_count(), 0);
        assert!(bare.to_pdf().expect("pdf").starts_with(b"%PDF"));
    }

    /// One `/Contents` entry per page dictionary.
    fn page_count(pdf: &str) -> usize {
        pdf.matches("/Contents ").count()
    }

    #[test]
    fn pdf_rendering_is_byte_identical_for_the_same_incident() {
        let first = report().to_pdf().expect("pdf");
        assert_eq!(first, report().to_pdf().expect("pdf"));
        let text = String::from_utf8_lossy(&first).to_string();
        // The same model feeds both formats, so the PDF carries the same
        // fixed occurrence time and no time of generation.
        assert!(text.contains("2023-11-14T22:13:20Z"));
        assert!(!text.contains("/CreationDate") && !text.contains("/ModDate"));
    }

    #[test]
    fn the_pdf_renders_the_same_model_as_the_html() {
        let text = String::from_utf8_lossy(&report().to_pdf().expect("pdf")).to_string();
        assert!(text.contains("AS64500 Example Transit"));
        assert!(text.contains("no reply"), "a silent hop is labelled");
        assert!(text.contains("loss begins at hop 2"));
        assert_eq!(page_count(&text), 1, "a two-hop report is one page");
    }

    #[test]
    fn a_long_incident_report_paginates_and_repeats_the_hop_header() {
        let long = IncidentReport {
            hops: (0..200)
                .map(|index| ReportHop {
                    ttl: (index % 255) as u8,
                    address: Some(format!("192.0.2.{}", index % 255)),
                    sent: 3,
                    received: 3,
                    ..ReportHop::default()
                })
                .collect(),
            ..report()
        };
        let text = String::from_utf8_lossy(&long.to_pdf().expect("pdf")).to_string();
        let pages = page_count(&text);
        assert!(pages > 1, "200 hops cannot fit on one page");
        assert_eq!(
            text.matches("(Hop ").count(),
            pages,
            "every page repeats the column header"
        );
        assert!(text.contains(&format!("Page {pages} of {pages}")));
    }
}
