//! Writes sample incident reports (HTML and PDF) for visual review.
//!
//! `cargo run -p uplink-core --example report_samples -- <output dir>`. The
//! samples cover an analysed outage in the default dark theme and a light
//! theme, a 30-hop path with long operator names, a route change and an
//! incident recorded without evidence. Output is deterministic, so a second
//! run rewrites identical files.

use std::path::{Path, PathBuf};

use uplink_core::reports::{
    BlamedHop, CauseAnalysis, CauseRule, Caveat, EvidenceRole, IncidentDetail, IncidentInput,
    IncidentReport, ReportEvidenceRow, ReportHop, ReportOutage, ReportPalette, ReportTheme, Rgb,
    RouteComparison, RouteHop, ThemeMode, TraceSource,
};

const TS: i64 = 1_700_000_000_000;
const MINUTE: i64 = 60_000;

fn main() -> std::io::Result<()> {
    let dir: PathBuf = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("report-samples"), PathBuf::from);
    std::fs::create_dir_all(&dir)?;

    let outage = IncidentReport::from_input(outage_input());
    write(&dir, "outage-dark", &outage)?;
    write(
        &dir,
        "outage-light",
        &IncidentReport {
            theme: light_theme(),
            ..outage
        },
    )?;
    write(
        &dir,
        "long-path",
        &IncidentReport::from_input(long_path_input()),
    )?;
    write(
        &dir,
        "route-change",
        &IncidentReport::from_input(route_input()),
    )?;
    write(
        &dir,
        "no-evidence",
        &IncidentReport::from_input(legacy_input()),
    )?;
    println!("wrote samples to {}", dir.display());
    Ok(())
}

fn write(dir: &Path, name: &str, report: &IncidentReport) -> std::io::Result<()> {
    std::fs::write(dir.join(format!("{name}.html")), report.to_html())?;
    let pdf = report
        .to_pdf()
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    std::fs::write(dir.join(format!("{name}.pdf")), pdf)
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

fn hop(ttl: u8, operator: (u32, &str), received: u32, rtt: f64) -> ReportHop {
    ReportHop {
        ttl,
        address: (received > 0).then(|| format!("198.51.100.{ttl}")),
        asn: (received > 0).then_some(operator.0),
        as_name: (received > 0).then(|| operator.1.to_string()),
        sent: 10,
        received,
        loss_pct: Some(f64::from(10 - received) * 10.0),
        rtt_avg_ms: (received > 0).then_some(rtt),
        blamed: false,
    }
}

fn outage_input() -> IncidentInput {
    let mut hops = vec![
        hop(1, (64496, "Home Router"), 10, 0.8),
        hop(2, (64497, "Metro Access Network"), 10, 6.2),
        hop(3, (64497, "Metro Access Network"), 9, 7.9),
        hop(
            4,
            (64500, "Example Transit Networks International"),
            10,
            14.3,
        ),
        hop(5, (64501, "Backbone Exchange"), 0, 0.0),
        hop(6, (64502, "Cloud Edge"), 0, 0.0),
    ];
    hops[4].blamed = true;
    let row = |ttl: u8, role: EvidenceRole, answered: bool, loss: f64, rtt: Option<f64>| {
        ReportEvidenceRow {
            ttl,
            address: answered.then(|| format!("198.51.100.{ttl}")),
            role: Some(role),
            answered,
            sent: 30,
            received: if answered { 30 } else { 0 },
            loss_pct: loss,
            rtt_avg_ms: rtt,
            rtt_healthy_ms: rtt.map(|rtt| rtt * 0.9),
        }
    };
    IncidentInput {
        target_id: "api-prod".into(),
        target_name: "Payments API <prod>".into(),
        detail: IncidentDetail::Outage {
            consecutive_failures: 3,
        },
        summary:
            "Payments API <prod> unreachable after 3 failed checks; loss begins at hop 5 (no reply)"
                .into(),
        occurred_unix_ms: TS,
        hops,
        trace: TraceSource::FailingRun {
            finished_unix_ms: TS,
        },
        analysis: Some(CauseAnalysis {
            rule: Some(CauseRule::LastAnsweringHop),
            ttl: 5,
            operator: Some("AS64501 Backbone Exchange".into()),
            address: None,
            failed_runs: 3,
            streak_started_unix_ms: Some(TS - 3 * MINUTE),
            destination_loss_pct: Some(100.0),
            persistence_ratio: None,
            evidence: vec![
                row(3, EvidenceRole::Upstream, true, 10.0, Some(7.9)),
                row(4, EvidenceRole::Upstream, true, 0.0, Some(14.3)),
                row(5, EvidenceRole::Cause, false, 100.0, None),
                row(6, EvidenceRole::Downstream, false, 100.0, None),
                row(9, EvidenceRole::Destination, false, 100.0, None),
            ],
            caveats: vec![
                Caveat::CauseDidNotReply,
                Caveat::RateLimitedHopsSkipped(vec![3]),
            ],
        }),
        blamed: None,
        outage: Some(ReportOutage {
            started_unix_ms: Some(TS - 3 * MINUTE),
            recovered_unix_ms: Some(TS + 9 * MINUTE),
            duration_ms: Some(12 * MINUTE as u64),
        }),
        route_change: None,
    }
}

fn long_path_input() -> IncidentInput {
    let hops = (1..=30u8)
        .map(|ttl| {
            let mut hop = hop(
                ttl,
                (
                    64_500 + u32::from(ttl),
                    "Example Transit Networks International Holdings Limited",
                ),
                if ttl == 17 { 6 } else { 10 },
                f64::from(ttl) * 3.1,
            );
            hop.address = Some(format!("2001:db8:ffff:{ttl:x}::1"));
            hop.blamed = ttl == 17;
            hop
        })
        .collect();
    IncidentInput {
        target_id: "cdn".into(),
        target_name: "Global CDN".into(),
        detail: IncidentDetail::PacketLoss {
            loss_pct: 40.0,
            threshold_pct: 20.0,
            from_ttl: Some(17),
        },
        summary: "Global CDN lost 40% of probes; loss begins at hop 17".into(),
        occurred_unix_ms: TS,
        hops,
        trace: TraceSource::FailingRun {
            finished_unix_ms: TS,
        },
        analysis: Some(CauseAnalysis {
            rule: Some(CauseRule::LossOnset),
            ttl: 17,
            operator: Some(
                "AS64517 Example Transit Networks International Holdings Limited".into(),
            ),
            address: Some("2001:db8:ffff:11::1".into()),
            failed_runs: 1,
            destination_loss_pct: Some(40.0),
            persistence_ratio: Some(0.9),
            caveats: vec![Caveat::SingleRunEvidence],
            ..CauseAnalysis::default()
        }),
        blamed: None,
        outage: None,
        route_change: None,
    }
}

fn route_input() -> IncidentInput {
    let route_hop = |last: u8, operator: &str, country: &str, rtt: f64| RouteHop {
        address: Some(format!("203.0.113.{last}")),
        operator: Some(operator.to_string()),
        country: Some(country.to_string()),
        rtt_avg_ms: Some(rtt),
    };
    let route = RouteComparison::compare(
        vec![
            route_hop(1, "AS64496 Home Router", "US", 0.8),
            route_hop(2, "AS64497 Metro Access", "US", 6.0),
            route_hop(3, "AS64510 Old Transit", "US", 12.0),
            route_hop(9, "AS64520 Payments", "US", 18.0),
        ],
        vec![
            route_hop(1, "AS64496 Home Router", "US", 0.9),
            route_hop(2, "AS64497 Metro Access", "US", 6.1),
            route_hop(30, "AS64530 New Transit", "DE", 41.0),
            route_hop(31, "AS64530 New Transit", "DE", 44.0),
            RouteHop::default(),
            route_hop(9, "AS64520 Payments", "US", 52.0),
        ],
    );
    IncidentInput {
        target_id: "api-prod".into(),
        target_name: "Payments API".into(),
        detail: IncidentDetail::RouteChange,
        summary: "Payments API now takes a different route (4 -> 6 hops, first at hop 3)".into(),
        occurred_unix_ms: TS,
        hops: Vec::new(),
        trace: TraceSource::RouteChange,
        analysis: None,
        blamed: None,
        outage: None,
        route_change: Some(route),
    }
}

fn legacy_input() -> IncidentInput {
    IncidentInput {
        target_id: "nas".into(),
        target_name: "Caf\u{e9} NAS \u{2603}".into(),
        detail: IncidentDetail::Outage {
            consecutive_failures: 3,
        },
        summary: "Caf\u{e9} NAS \u{2603} unreachable after 3 failed checks".into(),
        occurred_unix_ms: TS,
        hops: Vec::new(),
        trace: TraceSource::Missing,
        analysis: None,
        blamed: Some(BlamedHop {
            ttl: 2,
            operator: None,
            address: None,
        }),
        outage: Some(ReportOutage::default()),
        route_change: None,
    }
}
