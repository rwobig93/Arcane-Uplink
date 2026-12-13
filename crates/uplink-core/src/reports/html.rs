//! The self-contained HTML rendering of an [`IncidentReport`].
//!
//! One small writer per section keeps each part testable. Every piece of
//! report text passes through [`escape`]; colours come only from the parsed
//! theme as re-emitted hex. Nothing is loaded from outside the document: no
//! fonts, scripts, images or links.

use std::fmt::Write as _;

use crate::export::Cell;

use super::diagram::{self, PathDiagram};
use super::model::{IncidentReport, ReportCause};
use super::narrative::role_label;
use super::route::{RouteComparison, RouteSide};
use super::theme::{ReportPalette, Rgb, ThemeMode};
use super::{escape, render_cell, HTML_DIAGRAM_WIDTH};

/// Marker text next to the blamed hop, so colour is never the only signal.
const CAUSE_MARKER: &str = "Likely cause";

/// Renders `report` as one HTML document.
pub(super) fn render(report: &IncidentReport) -> String {
    let mut html = HtmlReport {
        report,
        out: String::new(),
    };
    html.document();
    html.out
}

struct HtmlReport<'a> {
    report: &'a IncidentReport,
    out: String,
}

impl HtmlReport<'_> {
    fn document(&mut self) {
        let title = escape(&self.report.title());
        let _ = write!(
            self.out,
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\" />\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n\
<title>{title}</title>\n\
<meta name=\"report-theme\" content=\"{theme}\" />\n<style>\n{style}</style>\n</head>\n\
<body>\n<div class=\"page\">\n",
            theme = escape(self.report.theme.name()),
            style = stylesheet(self.report),
        );
        self.header();
        self.summary();
        self.facts();
        self.cause_card();
        match &self.report.route_change {
            Some(route) => self.route_change(route),
            None => self.path_section(),
        }
        self.footer();
        self.out.push_str("</div>\n</body>\n</html>\n");
    }

    fn header(&mut self) {
        let report = self.report;
        let severity = report.severity.css();
        let _ = write!(
            self.out,
            "<header class=\"band\">\n<span class=\"badge {severity}\">{kind}</span>\n<h1>{name}</h1>\n<p class=\"meta\">",
            kind = escape(&report.kind),
            name = escape(&report.target_name),
        );
        if let Some(status) = report.status_line() {
            let _ = write!(
                self.out,
                "<span class=\"status\">{}</span> - ",
                escape(&status)
            );
        }
        let _ = write!(
            self.out,
            "Occurred {}</p>\n</header>\n",
            escape(&super::format_unix_ms(report.occurred_unix_ms))
        );
    }

    fn summary(&mut self) {
        let _ = writeln!(
            self.out,
            "<p class=\"summary\">{}</p>",
            escape(&self.report.summary)
        );
    }

    fn facts(&mut self) {
        if self.report.facts.is_empty() {
            return;
        }
        self.out
            .push_str("<section class=\"details\">\n<h2>Details</h2>\n<dl class=\"facts\">");
        for fact in &self.report.facts {
            let _ = write!(
                self.out,
                "<div class=\"fact\"><dt>{}</dt><dd>{}</dd></div>",
                escape(&fact.label),
                escape(&fact.value)
            );
        }
        self.out.push_str("</dl>\n</section>\n");
    }

    fn cause_card(&mut self) {
        let Some(cause) = &self.report.cause else {
            return;
        };
        let class = if cause.recorded {
            format!("card cause {}", self.report.severity.css())
        } else {
            "card cause unrecorded".to_string()
        };
        let _ = write!(
            self.out,
            "<section class=\"{class}\">\n<h2>Likely cause</h2>\n"
        );
        if let Some(headline) = cause.headline() {
            let _ = writeln!(self.out, "<p class=\"hop\">{}</p>", escape(&headline));
        }
        let _ = writeln!(self.out, "<p class=\"basis\">{}</p>", escape(&cause.basis));
        if !cause.reasons.is_empty() {
            self.out.push_str("<h3>Why</h3>\n<ul class=\"reasons\">");
            for reason in &cause.reasons {
                let _ = write!(self.out, "<li>{}</li>", escape(reason));
            }
            self.out.push_str("</ul>\n");
        }
        if !cause.caveats.is_empty() {
            self.out
                .push_str("<div class=\"caveats\">\n<h3>Keep in mind</h3>\n<ul>");
            for caveat in &cause.caveats {
                let _ = write!(self.out, "<li>{}</li>", escape(caveat));
            }
            self.out.push_str("</ul>\n</div>\n");
        }
        self.evidence_table(cause);
        self.out.push_str("</section>\n");
    }

    fn evidence_table(&mut self, cause: &ReportCause) {
        if cause.evidence.is_empty() {
            return;
        }
        self.out.push_str(
            "<h3>Evidence when the incident fired</h3>\n<div class=\"table-wrap\"><table class=\"evidence\"><thead><tr><th class=\"num\">Hop</th><th>Role</th><th>Address</th><th class=\"num\">Loss %</th><th class=\"num\">Avg RTT (ms)</th><th class=\"num\">Healthy RTT (ms)</th></tr></thead><tbody>",
        );
        for row in &cause.evidence {
            let is_cause = cause.ttl == Some(row.ttl);
            let class = if is_cause { " class=\"blamed\"" } else { "" };
            let role = row.role.map_or("", role_label);
            let address = match (&row.address, row.answered) {
                (Some(address), _) => address.clone(),
                (None, false) => "no reply".to_string(),
                (None, true) => "-".to_string(),
            };
            let _ = write!(
                self.out,
                "<tr{class}><td class=\"num\">{ttl}</td><td>{role}</td><td class=\"addr\">{address}</td><td class=\"num\">{loss}</td><td class=\"num\">{rtt}</td><td class=\"num\">{healthy}</td></tr>",
                ttl = row.ttl,
                role = escape(role),
                address = escape(&address),
                loss = render_cell(&Cell::Float(row.loss_pct)),
                rtt = render_cell(&row.rtt_avg_ms.into()),
                healthy = render_cell(&row.rtt_healthy_ms.into()),
            );
        }
        self.out.push_str("</tbody></table></div>\n");
    }

    fn path_section(&mut self) {
        let report = self.report;
        self.out
            .push_str("<section class=\"path\">\n<h2>Path</h2>\n");
        if !report.hops.is_empty() {
            let _ = writeln!(
                self.out,
                "<figure>{svg}<figcaption>Each circle is a hop, numbered by its distance from this machine. The table below lists every hop in full.</figcaption></figure>",
                svg = report.path_svg(),
            );
        }
        if let Some(note) = &report.trace_note {
            let _ = writeln!(self.out, "<p class=\"note\">{}</p>", escape(note));
        }
        if !report.hops.is_empty() {
            self.hop_table();
        }
        self.out.push_str("</section>\n");
    }

    fn hop_table(&mut self) {
        let report = self.report;
        let table = report.hop_table();
        let numeric = |header: &str| {
            matches!(
                header,
                "Hop" | "Sent" | "Received" | "Loss %" | "Avg RTT (ms)"
            )
        };
        self.out
            .push_str("<div class=\"table-wrap\"><table class=\"hops\"><thead><tr>");
        for header in table.headers() {
            let class = if numeric(header) {
                " class=\"num\""
            } else {
                ""
            };
            let _ = write!(self.out, "<th{class}>{}</th>", escape(header));
        }
        self.out.push_str("<th>Note</th></tr></thead><tbody>");
        for (index, row) in table.rows().iter().enumerate() {
            let hop = report.hops.get(index);
            let blamed = hop.is_some_and(|hop| hop.blamed);
            let class = if blamed { " class=\"blamed\"" } else { "" };
            let _ = write!(self.out, "<tr{class}>");
            for (column, cell) in row.iter().enumerate() {
                let header = table.headers()[column].as_str();
                let mut classes = Vec::new();
                if numeric(header) {
                    classes.push("num");
                }
                if header == "Address" {
                    classes.push("addr");
                }
                if header == "Loss %" {
                    if let Some(level) = hop.and_then(|hop| report.loss_level(hop)) {
                        classes.push(level.css());
                    }
                }
                let class = if classes.is_empty() {
                    String::new()
                } else {
                    format!(" class=\"{}\"", classes.join(" "))
                };
                let _ = write!(self.out, "<td{class}>{}</td>", escape(&render_cell(cell)));
            }
            let note = if blamed {
                format!("<span class=\"marker\">{CAUSE_MARKER}</span>")
            } else {
                String::new()
            };
            let _ = write!(self.out, "<td>{note}</td></tr>");
        }
        self.out.push_str("</tbody></table></div>\n");
    }

    fn route_change(&mut self, route: &RouteComparison) {
        self.out
            .push_str("<section class=\"route\">\n<h2>Route change</h2>\n");
        for line in route.context() {
            let _ = writeln!(self.out, "<p>{}</p>", escape(&line));
        }
        let palette = self.report.theme.colors();
        for (side, heading) in [
            (RouteSide::Before, "Before the change"),
            (RouteSide::After, "After the change"),
        ] {
            let nodes = route.diagram_nodes(side);
            let _ = writeln!(self.out, "<h3>{heading}</h3>");
            if nodes.is_empty() {
                self.out
                    .push_str("<p class=\"note\">No hops were recorded for this route.</p>\n");
                continue;
            }
            let svg = PathDiagram::layout(&nodes, HTML_DIAGRAM_WIDTH).to_svg(palette);
            let _ = writeln!(self.out, "<figure>{svg}</figure>");
        }
        self.out.push_str(
            "<h3>Hop by hop</h3>\n<div class=\"table-wrap\"><table class=\"route-table\"><thead><tr><th class=\"num\">Hop</th><th>Before</th><th class=\"num\">RTT before</th><th>After</th><th class=\"num\">RTT after</th><th>Status</th></tr></thead><tbody>",
        );
        for row in &route.rows {
            let class = if row.change.is_change() {
                " class=\"changed\""
            } else {
                ""
            };
            let side = |hop: Option<&super::route::RouteHop>| {
                hop.map_or_else(|| "-".to_string(), super::route::RouteHop::describe)
            };
            let rtt = |hop: Option<&super::route::RouteHop>| {
                hop.map_or_else(|| "-".to_string(), super::route::RouteHop::rtt_text)
            };
            let _ = write!(
                self.out,
                "<tr{class}><td class=\"num\">{ttl}</td><td>{before}</td><td class=\"num\">{rtt_before}</td><td>{after}</td><td class=\"num\">{rtt_after}</td><td><span class=\"marker\">{status}</span></td></tr>",
                ttl = row.ttl,
                before = escape(&side(row.before.as_ref())),
                rtt_before = escape(&rtt(row.before.as_ref())),
                after = escape(&side(row.after.as_ref())),
                rtt_after = escape(&rtt(row.after.as_ref())),
                status = escape(row.change.label()),
            );
        }
        self.out.push_str("</tbody></table></div>\n</section>\n");
    }

    fn footer(&mut self) {
        self.out.push_str(
            "<footer>Generated by Arcane Uplink from the incident as the agent recorded it.</footer>\n",
        );
    }
}

/// The report stylesheet: the theme's colours on screen and the print-safe
/// colours on paper. Every colour is re-emitted from a parsed [`Rgb`], never
/// copied from caller text.
fn stylesheet(report: &IncidentReport) -> String {
    let screen = report.theme.colors();
    let print = *report.theme.print_safe().colors();
    format!(
        ":root{{{screen_vars}}}\n{BASE_CSS}@media print{{\n:root{{{print_vars}}}\n{PRINT_CSS}{print_diagram}\n}}\n",
        screen_vars = palette_vars(screen, report.theme.mode()),
        print_vars = palette_vars(&print, ThemeMode::Light),
        print_diagram = diagram::diagram_css(&print),
    )
}

/// CSS custom properties for one palette.
pub(super) fn palette_vars(palette: &ReportPalette, mode: ThemeMode) -> String {
    let tint = |color: Rgb| palette.tint(color).hex();
    format!(
        "color-scheme:{mode};--bg:{bg};--panel:{panel};--border:{border};--text:{text};--muted:{muted};--accent:{accent};--danger:{danger};--blamed:{blamed};--warning:{warning};--success:{success};--info:{info};--on-accent:{on_accent};--warn-tint:{warn_tint};--danger-tint:{danger_tint}",
        mode = mode.css(),
        bg = palette.base.hex(),
        panel = palette.panel.hex(),
        border = palette.border.hex(),
        text = palette.text.hex(),
        muted = palette.text_muted.hex(),
        accent = palette.accent.hex(),
        danger = palette.danger.hex(),
        blamed = tint(palette.danger),
        warning = palette.warning.hex(),
        success = palette.success.hex(),
        info = palette.info.hex(),
        on_accent = palette.accent.ink().hex(),
        warn_tint = tint(palette.warning),
        danger_tint = tint(palette.danger),
    )
}

/// Layout rules shared by every theme; colours come from the custom
/// properties only.
const BASE_CSS: &str = "*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--text);font:15px/1.5 system-ui,-apple-system,'Segoe UI',Roboto,'Helvetica Neue',Arial,sans-serif}
.page{max-width:960px;margin:0 auto;padding:24px 20px 40px}
.band{background:var(--accent);color:var(--on-accent);border-radius:10px;padding:16px 20px;margin:0 0 18px}
.band h1{margin:8px 0 4px;font-size:1.5rem;line-height:1.25;overflow-wrap:anywhere}
.band .meta{margin:0}
.band .status{font-weight:700}
.badge{display:inline-block;padding:2px 10px;border-radius:999px;background:var(--bg);font-weight:700;font-size:.8rem}
.badge.danger{color:var(--danger)}
.badge.warning{color:var(--warning)}
.badge.info{color:var(--info)}
.badge.success{color:var(--success)}
.summary{font-size:1.05rem;margin:0 0 20px;overflow-wrap:anywhere}
section{margin:0 0 24px}
h2{font-size:1.1rem;margin:0 0 10px}
h3{font-size:.95rem;margin:14px 0 6px}
.facts{display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:8px;margin:0}
.fact{background:var(--panel);border:1px solid var(--border);border-radius:8px;padding:8px 12px}
.fact dt{color:var(--muted);font-size:.8rem}
.fact dd{margin:0;font-weight:600;overflow-wrap:anywhere}
.card{background:var(--panel);border:1px solid var(--border);border-left:5px solid var(--danger);border-radius:8px;padding:14px 18px}
.card.warning{border-left-color:var(--warning)}
.card.unrecorded{border-left-color:var(--muted)}
.card h2{margin-bottom:6px}
.card .hop{font-weight:700;margin:0 0 6px;overflow-wrap:anywhere}
.card .basis{margin:0 0 6px}
.card ul{margin:4px 0 8px;padding-left:22px}
.caveats{border-top:1px dashed var(--border);margin-top:10px;color:var(--muted);font-style:italic}
.note{color:var(--muted);font-size:.9rem}
figure{margin:0 0 10px}
figure svg{display:block;width:100%;height:auto}
figcaption{color:var(--muted);font-size:.85rem;margin-top:4px}
.table-wrap{overflow-x:auto}
table{border-collapse:collapse;width:100%;font-size:.9rem}
th,td{border-bottom:1px solid var(--border);padding:6px 8px;text-align:left;vertical-align:top}
th{background:var(--panel);font-weight:700}
th.num,td.num{text-align:right;font-variant-numeric:tabular-nums}
td.addr{font-family:ui-monospace,'Cascadia Mono',Consolas,'Liberation Mono',monospace;overflow-wrap:anywhere}
tr.blamed td{background:var(--blamed);font-weight:600}
tr.changed td{background:var(--warn-tint)}
td.loss-some{background:var(--warn-tint)}
td.loss-high{background:var(--danger-tint);font-weight:700}
.marker{font-weight:700}
footer{color:var(--muted);font-size:.8rem;border-top:1px solid var(--border);padding-top:10px;margin-top:32px}
@media (max-width:600px){.page{padding:12px}.band{padding:12px 14px}.band h1{font-size:1.25rem}}
";

/// Paper rules: keep cards and figures whole and print the fills that carry
/// meaning.
const PRINT_CSS: &str = "body{font-size:11pt}
.page{max-width:none;padding:0}
.band,.badge,.fact,.card,th,tr.blamed td,tr.changed td,td.loss-some,td.loss-high{-webkit-print-color-adjust:exact;print-color-adjust:exact}
.band,.card,.fact,figure,tr{break-inside:avoid}
h2,h3{break-after:avoid}
.table-wrap{overflow:visible}
";
