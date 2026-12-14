//! Renders the documentation sample incident report from fixed fictional data.
//!
//! `cargo run -p uplink-core --example render_demo_report -- --out <dir>
//! [--theme dark|light|both]` writes `report-<theme>.html` and
//! `report-<theme>.pdf` for each theme. The report is a route change on a
//! fictional Contoso payments path using documentation address ranges.
//! Output is deterministic, so a second run rewrites identical files.

use std::path::PathBuf;

use uplink_core::reports::{
    IncidentDetail, IncidentInput, IncidentReport, ReportPalette, ReportTheme, Rgb,
    RouteComparison, RouteHop, ThemeMode, TraceSource,
};

const OCCURRED_UNIX_MS: i64 = 1_767_268_800_000;

fn main() -> Result<(), String> {
    let mut out = PathBuf::from("target/demo-report");
    let mut theme = "both".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--out" => out = PathBuf::from(value),
            "--theme" => theme = value,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let themes: Vec<(&str, ReportTheme)> = match theme.as_str() {
        "dark" => vec![("dark", ReportTheme::default())],
        "light" => vec![("light", light_theme())],
        "both" => vec![("dark", ReportTheme::default()), ("light", light_theme())],
        other => return Err(format!("theme must be dark, light or both, not {other}")),
    };
    std::fs::create_dir_all(&out).map_err(|err| err.to_string())?;
    for (name, theme) in themes {
        let report = IncidentReport {
            theme,
            ..IncidentReport::from_input(route_change_input())
        };
        let pdf = report.to_pdf().map_err(|err| err.to_string())?;
        std::fs::write(out.join(format!("report-{name}.html")), report.to_html())
            .map_err(|err| err.to_string())?;
        std::fs::write(out.join(format!("report-{name}.pdf")), pdf)
            .map_err(|err| err.to_string())?;
    }
    println!("wrote demo report to {}", out.display());
    Ok(())
}

fn light_theme() -> ReportTheme {
    ReportTheme::new(
        "Daylight",
        ThemeMode::Light,
        ReportPalette {
            base: Rgb(0xf7, 0xf8, 0xfa),
            panel: Rgb(0xff, 0xff, 0xff),
            border: Rgb(0xd5, 0xdb, 0xe3),
            text: Rgb(0x12, 0x18, 0x24),
            text_muted: Rgb(0x52, 0x5d, 0x6e),
            accent: Rgb(0x1f, 0x6f, 0xeb),
            accent2: Rgb(0xb4, 0x3c, 0xc8),
            success: Rgb(0x1a, 0x7f, 0x37),
            warning: Rgb(0x9a, 0x67, 0x00),
            danger: Rgb(0xcf, 0x22, 0x2e),
            info: Rgb(0x09, 0x69, 0xda),
        },
    )
    .expect("a valid theme")
}

fn hop(address: &str, operator: &str, country: &str, rtt_ms: f64) -> RouteHop {
    RouteHop {
        address: Some(address.to_string()),
        operator: Some(operator.to_string()),
        country: Some(country.to_string()),
        rtt_avg_ms: Some(rtt_ms),
    }
}

fn route_change_input() -> IncidentInput {
    let route = RouteComparison::compare(
        vec![
            hop("192.0.2.1", "AS64496 Contoso Edge", "US", 0.8),
            hop("192.0.2.17", "AS64497 Woodgrove Access", "US", 6.0),
            hop("198.51.100.9", "AS64510 Fabrikam Transit", "US", 12.0),
            hop("203.0.113.40", "AS64520 Contoso Payments", "US", 18.0),
        ],
        vec![
            hop("192.0.2.1", "AS64496 Contoso Edge", "US", 0.9),
            hop("192.0.2.17", "AS64497 Woodgrove Access", "US", 6.1),
            hop("198.51.100.77", "AS64530 Northwind Carrier", "DE", 41.0),
            hop("198.51.100.78", "AS64530 Northwind Carrier", "DE", 44.0),
            RouteHop::default(),
            hop("203.0.113.40", "AS64520 Contoso Payments", "US", 52.0),
        ],
    );
    IncidentInput {
        target_id: "payments-api".into(),
        target_name: "Contoso Payments API".into(),
        detail: IncidentDetail::RouteChange,
        summary: "Contoso Payments API now takes a different route (4 -> 6 hops, first at hop 3)"
            .into(),
        occurred_unix_ms: OCCURRED_UNIX_MS,
        hops: Vec::new(),
        trace: TraceSource::RouteChange,
        analysis: None,
        blamed: None,
        outage: None,
        route_change: Some(route),
    }
}
