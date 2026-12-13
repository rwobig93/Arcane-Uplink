//! Shareable incident reports (text, HTML and PDF).
//!
//! An [`IncidentReport`] is one reachability incident worded for a reader:
//! a header with kind and status, the details grid, the likely cause with its
//! evidence and caveats, and the path - or, for a route change, both routes
//! side by side. [`narrative`] holds all of the wording, built from neutral
//! inputs ([`IncidentInput`]), so both renderers only lay text out.
//!
//! [`IncidentReport::to_html`] writes a self-contained HTML document with a
//! **static** inline SVG snapshot of the path. Static is the requirement - a
//! report is meant to be read outside the running app, so nothing here embeds
//! the interactive path graph or loads anything over the network.
//!
//! [`IncidentReport::to_pdf`] renders the same model - not the HTML string -
//! through [`PdfDocument`], so the two formats cannot drift apart. Both draw
//! the path from one [`PathDiagram`] layout (SVG in HTML, vector paths in the
//! PDF).
//!
//! Colours come from the report's [`ReportTheme`]: the HTML uses the theme
//! as is with a print stylesheet switching to [`ReportTheme::print_safe`],
//! and the PDF is always the print-safe light paper version.
//!
//! Rendering is deterministic: the same report always produces the same
//! bytes. There is no generation timestamp, no map iteration and every number
//! is formatted to a fixed precision, so two runs over the same incident are
//! byte-identical and a report can be diffed or checksummed.
//!
//! The types here are deliberately neutral (plain strings and numbers) rather
//! than `uplink-proto` types: every crate depends on `uplink-core`, so it must
//! not depend on the protocol crate. Callers map their own types in.

mod diagram;
mod html;
mod metrics;
mod model;
mod narrative;
mod pdf;
mod pdf_report;
mod route;
mod theme;

use thiserror::Error;

use crate::export::{Cell, ExportError, ExportTable};

pub use diagram::{
    Bounds, Connector, ConnectorKind, DiagramLayout, DiagramNode, LabelKind, NodeState, NodeStyle,
    PathDiagram, PlacedLabel, PlacedNode, PlacedText, Point, Segment,
};
pub use metrics::{encode, is_encodable, Face, ELLIPSIS};
pub use model::{
    EvidenceRole, IncidentReport, LossLevel, ReportCause, ReportEvidenceRow, ReportFact, ReportHop,
    ReportOutage, ReportSeverity,
};
pub use narrative::{
    basis_text, caveat_text, duration_text, outage_status, role_label, BlamedHop, CauseAnalysis,
    CauseRule, Caveat, IncidentDetail, IncidentInput, TraceSource, NO_EVIDENCE,
};
pub use pdf::{
    Align, Card, CardLine, Column, Header, PdfDocument, Table, TableCell, TableRow, TextStyle,
    Tone, CONTENT_WIDTH, REPLACED_NOTE,
};
pub use route::{RouteChangeKind, RouteComparison, RouteHop, RouteRow, RouteSide, RouteSummary};
pub use theme::{
    PaletteInput, ReportPalette, ReportTheme, Rgb, ThemeError, ThemeMode, MAX_THEME_NAME,
    MIN_TEXT_CONTRAST,
};

/// The width the HTML report lays its path diagrams out at; the SVG scales
/// with the page from there.
pub const HTML_DIAGRAM_WIDTH: f32 = 640.0;

/// Why a report could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReportError {
    #[error("hop table: {0}")]
    Table(#[from] ExportError),
}

impl IncidentReport {
    /// A self-contained HTML document. Deterministic for a given report.
    pub fn to_html(&self) -> String {
        html::render(self)
    }

    /// The same report as a deterministic, paginated PDF document.
    pub fn to_pdf(&self) -> Result<Vec<u8>, ReportError> {
        ExportTable::from_rows(self.hops.iter().cloned())?;
        Ok(pdf_report::render(self))
    }
}

/// Fixed-precision rendering so the same data is always the same bytes.
fn render_cell(cell: &Cell) -> String {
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
            kind: "Target went down".into(),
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
            theme: ReportTheme::default(),
            severity: ReportSeverity::Danger,
            facts: vec![
                ReportFact::new("Target", "t1"),
                ReportFact::new("Occurred", "2023-11-14T22:13:20Z"),
            ],
            ..IncidentReport::default()
        }
    }

    /// A report with every optional section filled.
    fn full_report() -> IncidentReport {
        IncidentReport {
            cause: Some(ReportCause {
                ttl: Some(2),
                operator: "AS7922 Comcast".into(),
                address: Some("192.0.2.2".into()),
                basis: basis_text(CauseRule::LastAnsweringHop).into(),
                reasons: vec!["Hop 1 (192.0.2.1) still answered.".into()],
                caveats: vec![caveat_text(&Caveat::CauseDidNotReply)],
                evidence: vec![ReportEvidenceRow {
                    ttl: 2,
                    address: Some("192.0.2.2".into()),
                    role: Some(EvidenceRole::Cause),
                    loss_pct: 100.0,
                    ..ReportEvidenceRow::default()
                }],
                recorded: true,
            }),
            outage: Some(ReportOutage {
                started_unix_ms: Some(1_699_999_820_000),
                recovered_unix_ms: Some(1_700_000_240_000),
                duration_ms: Some(420_000),
            }),
            trace_note: TraceSource::FailingRun {
                finished_unix_ms: 1_700_000_000_000,
            }
            .note(),
            ..report()
        }
    }

    #[test]
    fn rendering_is_byte_identical_for_the_same_incident() {
        let first = full_report().to_html();
        assert_eq!(first, full_report().to_html());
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
        assert!(
            html.contains("<span class=\"marker\">Likely cause</span>"),
            "the blamed hop is marked in words, not colour alone"
        );
        assert!(html.contains("no reply"), "a silent hop is labelled");
        assert!(html.contains("-</td>"), "unknown cells render as a dash");
        assert!(html.starts_with("<!DOCTYPE html>"));
        // Shareable means self-contained: no external stylesheet, script or
        // image may be referenced.
        assert!(
            !html.contains("src=") && !html.contains("href=") && !html.contains("url("),
            "a report must embed everything it needs"
        );
    }

    #[test]
    fn hostile_text_in_every_section_is_escaped() {
        const HOSTILE: &str = "<script>x</script>";
        let hostile = || HOSTILE.to_string();
        let mut report = full_report();
        report.kind = hostile();
        report.summary = hostile();
        report.facts.push(ReportFact::new(hostile(), hostile()));
        report.trace_note = Some(hostile());
        let cause = report.cause.as_mut().unwrap();
        cause.operator = hostile();
        cause.address = Some(hostile());
        cause.basis = hostile();
        cause.reasons.push(hostile());
        cause.caveats.push(hostile());
        cause.evidence[0].address = Some(hostile());
        report.hops[0].as_name = Some(hostile());
        let html = report.to_html();
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.matches("&lt;script&gt;").count() >= 10);

        let route = IncidentReport {
            route_change: Some(RouteComparison::compare(
                vec![RouteHop {
                    address: Some(hostile()),
                    operator: Some(hostile()),
                    country: Some(hostile()),
                    rtt_avg_ms: None,
                }],
                vec![RouteHop::default()],
            )),
            ..report
        };
        assert!(!route.to_html().contains("<script>"));
    }

    #[test]
    fn theme_colours_appear_only_as_validated_hex() {
        let html = full_report().to_html();
        let (_, style) = html.split_once("<style>").unwrap();
        let (style, _) = style.split_once("</style>").unwrap();
        let mut colours = 0;
        for (at, _) in style.match_indices('#') {
            let hex = &style[at + 1..];
            let digits = hex
                .chars()
                .take_while(|ch| ch.is_ascii_hexdigit())
                .collect::<String>();
            assert_eq!(digits.len(), 6, "{}", &style[at..at + 10]);
            assert_eq!(digits, digits.to_lowercase());
            colours += 1;
        }
        assert!(colours > 20);
    }

    #[test]
    fn every_section_is_present_and_the_print_rules_keep_cards_whole() {
        let html = full_report().to_html();
        for expected in [
            "<header class=\"band\">",
            "<span class=\"badge danger\">Target went down</span>",
            "<span class=\"status\">Recovered after 7 min</span>",
            "<section class=\"details\">",
            "<section class=\"card cause danger\">",
            "<p class=\"hop\">Hop 2 - AS7922 Comcast (192.0.2.2)</p>",
            "<h3>Keep in mind</h3>",
            "<table class=\"evidence\">",
            "<p class=\"note\">Hops from the traced check at 2023-11-14T22:13:20Z, one of the checks behind this incident.</p>",
            "<table class=\"hops\">",
            "<footer>Generated by Arcane Uplink",
        ] {
            assert!(html.contains(expected), "missing {expected}");
        }
        let (_, print) = html.split_once("@media print").expect("print rules");
        assert!(print.contains("break-inside:avoid"));
        assert!(print.contains("print-color-adjust:exact"));
        // Loss is tinted, and the silent blamed hop is not called lossy.
        let lossy = IncidentReport {
            loss_threshold_pct: Some(20.0),
            hops: vec![ReportHop {
                ttl: 1,
                received: 7,
                loss_pct: Some(30.0),
                ..ReportHop::default()
            }],
            ..report()
        };
        assert!(lossy
            .to_html()
            .contains("<td class=\"num loss-high\">30.00</td>"));
        assert!(!html.contains("loss-high\">100.00"));
    }

    #[test]
    fn an_incident_without_evidence_says_so() {
        let html = IncidentReport {
            cause: Some(ReportCause::unrecorded(Some(&BlamedHop {
                ttl: 2,
                ..BlamedHop::default()
            }))),
            ..report()
        }
        .to_html();
        assert!(html.contains("<section class=\"card cause unrecorded\">"));
        assert!(html.contains(NO_EVIDENCE));
        assert!(!html.contains("<h3>Why</h3>"));
    }

    #[test]
    fn the_legend_table_holds_the_full_operator_the_diagram_truncates() {
        let name = "Example Transit Networks International Holdings Limited";
        let mut long = report();
        long.hops[0].as_name = Some(name.into());
        let svg = long.path_svg();
        assert!(!svg.contains(name), "the diagram label is truncated");
        assert!(svg.contains(ELLIPSIS));
        assert!(long.to_html().contains(&format!("<td>AS64500 {name}</td>")));
    }

    /// `(left, right, baseline)` of every label `<text>` in an SVG.
    fn label_spans(svg: &str) -> Vec<(f32, f32, String)> {
        let attr = |tag: &str, name: &str| -> Option<String> {
            let start = tag.find(&format!(" {name}=\""))? + name.len() + 3;
            let end = tag[start..].find('"')? + start;
            Some(tag[start..end].to_string())
        };
        svg.split("<text ")
            .skip(1)
            .filter(|tag| {
                tag.starts_with("class=\"operator\"") || tag.starts_with("class=\"address\"")
            })
            .map(|tag| {
                let x: f32 = attr(tag, "x").unwrap().parse().unwrap();
                let width: f32 = attr(tag, "textLength").unwrap().parse().unwrap();
                (x - width / 2.0, x + width / 2.0, attr(tag, "y").unwrap())
            })
            .collect()
    }

    #[test]
    fn a_long_path_wraps_instead_of_scrolling_and_labels_never_overlap() {
        let long = IncidentReport {
            hops: (1..=30)
                .map(|ttl| ReportHop {
                    ttl,
                    address: Some(format!("2001:db8::{ttl}")),
                    asn: Some(64_500 + u32::from(ttl)),
                    as_name: Some("Example Transit Networks International".into()),
                    received: 1,
                    ..ReportHop::default()
                })
                .collect(),
            ..report()
        };
        let layout = PathDiagram::layout(&long.diagram_nodes(), HTML_DIAGRAM_WIDTH);
        assert_eq!(layout.width, HTML_DIAGRAM_WIDTH);
        assert!(layout.rows > 1);
        let svg = long.path_svg();
        assert!(svg.contains(&format!("viewBox=\"0 0 {HTML_DIAGRAM_WIDTH} ")));
        // Through the rendered markup: label runs on one baseline never meet.
        let spans = label_spans(&svg);
        assert_eq!(spans.len(), 60, "an operator and an address per hop");
        for (index, (left, right, y)) in spans.iter().enumerate() {
            for (other_left, other_right, other_y) in &spans[index + 1..] {
                if y == other_y {
                    assert!(
                        right <= other_left || other_right <= left,
                        "labels at y={y} overlap"
                    );
                }
            }
        }
    }

    #[test]
    fn the_snapshot_is_static_inline_svg_with_one_node_per_hop() {
        let svg = report().path_svg();
        assert_eq!(svg.matches("<circle").count(), 2);
        assert_eq!(svg.matches("class=\"link\"").count(), 1, "hops are chained");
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
        // The blamed hop is visually distinct, in the theme's danger colour.
        assert!(svg.contains("class=\"node blamed\""));
        assert!(svg.contains(&ReportPalette::GLASS.danger.hex()));
    }

    #[test]
    fn a_route_change_shows_both_routes_and_marks_changes_in_words() {
        let hop = |last: u8| RouteHop {
            address: Some(format!("10.0.0.{last}")),
            ..RouteHop::default()
        };
        let html = IncidentReport {
            hops: Vec::new(),
            route_change: Some(RouteComparison::compare(
                vec![hop(1), hop(2), hop(3)],
                vec![hop(1), hop(9), hop(3)],
            )),
            ..report()
        }
        .to_html();
        assert_eq!(html.matches("<svg ").count(), 2, "before and after");
        assert!(html.contains("<h3>Before the change</h3>"));
        assert!(html.contains("<h3>After the change</h3>"));
        assert!(html.contains("class=\"node changed\""));
        assert!(html.contains(">Changed</text>"), "the diagram says changed");
        assert!(html.contains("<tr class=\"changed\">"));
        assert!(html.contains("<span class=\"marker\">changed</span>"));
        assert!(html.contains("first difference is at hop 2 (10.0.0.2 -&gt; 10.0.0.9)"));
        assert!(!html.contains("<table class=\"hops\">"));
    }

    #[test]
    fn the_html_uses_the_theme_on_screen_and_print_colours_on_paper() {
        let light = ReportTheme::new(
            "Paper",
            ThemeMode::Light,
            ReportPalette {
                base: Rgb(0xfa, 0xfa, 0xfa),
                danger: Rgb(0xff, 0x00, 0x00),
                ..ReportPalette::GLASS
            },
        )
        .expect("valid theme");
        let html = IncidentReport {
            theme: light.clone(),
            ..report()
        }
        .to_html();
        assert!(html.contains("color-scheme:light;--bg:#fafafa"));
        assert!(html.contains("--danger:#ff0000"));
        let print = light.print_safe();
        let (_, print_block) = html.split_once("@media print").expect("print rules");
        assert!(print_block.contains(&format!("--bg:{}", Rgb::WHITE.hex())));
        assert!(print_block.contains(&format!("--danger:{}", print.colors().danger.hex())));
        assert!(print_block.contains(".path-diagram .node.blamed"));
        assert!(html.contains("<meta name=\"report-theme\" content=\"Paper\" />"));
        // The default theme is the app's dark default.
        assert!(report()
            .to_html()
            .contains("color-scheme:dark;--bg:#030406"));
    }

    #[test]
    fn a_hostile_theme_name_is_escaped() {
        let theme = ReportTheme::new(
            "\"><script>x</script>",
            ThemeMode::Dark,
            ReportPalette::GLASS,
        )
        .expect("names are labels, so any text is accepted and escaped");
        let html = IncidentReport { theme, ..report() }.to_html();
        assert!(!html.contains("<script>"));
        assert!(html.contains("&quot;&gt;&lt;script&gt;"));
    }

    #[test]
    fn the_same_theme_and_incident_give_the_same_bytes() {
        let themed = || IncidentReport {
            theme: ReportTheme::new("Night", ThemeMode::Dark, ReportPalette::GLASS).unwrap(),
            ..full_report()
        };
        assert_eq!(themed().to_html(), themed().to_html());
        assert_eq!(themed().to_pdf().unwrap(), themed().to_pdf().unwrap());
    }

    #[test]
    fn an_incident_without_a_trace_still_renders() {
        let bare = IncidentReport {
            hops: Vec::new(),
            trace_note: TraceSource::Missing.note(),
            ..report()
        };
        let html = bare.to_html();
        assert!(!html.contains("<table class=\"hops\">"), "no hop table");
        assert!(html.contains("there is no hop table"));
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
        let first = full_report().to_pdf().expect("pdf");
        assert_eq!(first, full_report().to_pdf().expect("pdf"));
        let text = String::from_utf8_lossy(&first).to_string();
        // The same model feeds both formats, so the PDF carries the same
        // fixed occurrence time and no time of generation.
        assert!(text.contains("2023-11-14T22:13:20Z"));
        assert!(!text.contains("/CreationDate") && !text.contains("/ModDate"));
    }

    #[test]
    fn the_pdf_renders_the_same_model_as_the_html() {
        let report = full_report();
        let text = String::from_utf8_lossy(&report.to_pdf().expect("pdf")).to_string();
        let html = report.to_html();
        for fact in [
            "AS64500 Example Transit",
            "no reply",
            "loss begins at hop 2",
            "Recovered after 7 min",
            "Hop 1 (192.0.2.1) still answered.",
            "The blamed hop never replied, so its own numbers are unknown.",
            "one of the checks behind this incident.",
        ] {
            assert!(text.contains(fact), "pdf is missing {fact}");
            assert!(html.contains(fact), "html is missing {fact}");
        }
        for fact in &report.facts {
            assert!(text.contains(&format!("({})", fact.label)));
            assert!(html.contains(&format!("<dt>{}</dt>", fact.label)));
        }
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
        // Content streams in page order; the diagram comes first, then the
        // table runs to the last page with its header on every page.
        let streams: Vec<&str> = text
            .split("endstream")
            .filter(|chunk| chunk.contains("BT"))
            .collect();
        assert_eq!(streams.len(), pages);
        let first_table_page = streams
            .iter()
            .position(|stream| stream.contains("(Hop)"))
            .expect("the table is drawn");
        assert!(pages - first_table_page > 1, "the table spans pages");
        for (index, stream) in streams.iter().enumerate().skip(first_table_page) {
            assert_eq!(
                stream.matches("(Hop)").count(),
                1,
                "page {index} repeats the column header once"
            );
        }
        assert!(text.contains(&format!("Page {pages} of {pages}")));
    }
}
