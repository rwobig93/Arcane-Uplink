//! mtr-style hop table: hop, host, ASN, loss, sent and last/avg/best/worst/stdev latency.
//!
//! Rows come from the rolling per-hop window so a single noisy run does not dominate, falling
//! back to the latest run's own hops until that window has accumulated.

use std::cmp::Ordering;

use iced::widget::{container, row, space, text};
use iced::{Alignment, Background, Border, Color, Element, Theme};
use uplink_proto::reachability::{HopRef, HopStat};

use super::hop_format::{asn_label, format_loss, format_ms, host_label};
use super::model::path_layout::{hop_severity, is_blamed, HopSeverity};
use crate::kit::table::Column;

const TEXT_SIZE: f32 = 13.0;

#[derive(Debug, Clone, PartialEq)]
pub struct HopRow {
    pub ttl: u8,
    pub severity: HopSeverity,
    pub blamed: bool,
    pub host: String,
    pub asn: String,
    pub loss_pct: f64,
    pub loss: String,
    pub sent: String,
    pub avg_ms: Option<f64>,
    pub last: String,
    pub avg: String,
    pub best: String,
    pub worst: String,
    pub stdev: String,
}

impl HopRow {
    pub fn new(hop: &HopStat, blamed: Option<&HopRef>) -> Self {
        Self {
            ttl: hop.ttl,
            severity: hop_severity(hop),
            blamed: is_blamed(blamed, hop.ttl, hop.address),
            host: host_label(hop),
            asn: asn_label(hop.enrichment.as_ref()),
            loss_pct: hop.loss_pct,
            loss: format_loss(hop.loss_pct),
            sent: hop.sent.to_string(),
            avg_ms: hop.rtt_avg_ms,
            last: format_ms(hop.last_rtt_ms),
            avg: format_ms(hop.rtt_avg_ms),
            best: format_ms(hop.rtt_min_ms),
            worst: format_ms(hop.rtt_max_ms),
            stdev: format_ms(hop.jitter_ms),
        }
    }

    /// Rows in mtr order: by ttl, then as the hops arrived.
    pub fn rows(hops: &[HopStat], blamed: Option<&HopRef>) -> Vec<Self> {
        let mut rows: Vec<Self> = hops.iter().map(|h| Self::new(h, blamed)).collect();
        rows.sort_by_key(|r| r.ttl);
        rows
    }
}

fn severity_color(theme: &Theme, severity: HopSeverity) -> Color {
    let palette = theme.palette();
    match severity {
        HopSeverity::Ok => palette.success,
        HopSeverity::Warning => palette.warning,
        HopSeverity::Danger => palette.danger,
        HopSeverity::Unknown => Color {
            a: 0.5,
            ..palette.text
        },
    }
}

fn plain(value: &str) -> Element<'_, super::Message> {
    text(value).size(TEXT_SIZE).into()
}

fn hop_cell(row: &HopRow) -> Element<'_, super::Message> {
    let severity = row.severity;
    let dot = container(space().width(8).height(8)).style(move |theme: &Theme| container::Style {
        background: Some(Background::Color(severity_color(theme, severity))),
        border: Border {
            radius: 4.0.into(),
            ..Border::default()
        },
        ..container::Style::default()
    });
    let label = if row.blamed {
        format!("{} (blamed)", row.ttl)
    } else {
        row.ttl.to_string()
    };
    let blamed = row.blamed;
    let label = text(label)
        .size(TEXT_SIZE)
        .style(move |theme: &Theme| text::Style {
            color: blamed.then(|| theme.palette().danger),
        });
    row![dot, label]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
}

fn host_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.host)
}

fn asn_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.asn)
}

fn loss_cell(row: &HopRow) -> Element<'_, super::Message> {
    let severity = row.severity;
    text(row.loss.as_str())
        .size(TEXT_SIZE)
        .style(move |theme: &Theme| text::Style {
            color: (severity != HopSeverity::Ok).then(|| severity_color(theme, severity)),
        })
        .into()
}

fn sent_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.sent)
}

fn last_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.last)
}

fn avg_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.avg)
}

fn best_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.best)
}

fn worst_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.worst)
}

fn stdev_cell(row: &HopRow) -> Element<'_, super::Message> {
    plain(&row.stdev)
}

fn by_ttl(a: &HopRow, b: &HopRow) -> Ordering {
    a.ttl.cmp(&b.ttl)
}

fn by_loss(a: &HopRow, b: &HopRow) -> Ordering {
    a.loss_pct.total_cmp(&b.loss_pct)
}

/// Unknown averages sort after every measured one.
fn by_avg(a: &HopRow, b: &HopRow) -> Ordering {
    match (a.avg_ms, b.avg_ms) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

pub fn columns() -> Vec<Column<HopRow, super::Message>> {
    vec![
        Column::new("hop", "Hop", hop_cell)
            .fixed(120.0)
            .sortable(by_ttl),
        Column::new("host", "Host", host_cell).fill(3),
        Column::new("asn", "ASN", asn_cell).fill(3),
        Column::new("loss", "Packet loss (%)", loss_cell)
            .fixed(80.0)
            .sortable(by_loss),
        Column::new("sent", "Sent", sent_cell).fixed(60.0),
        Column::new("last", "Last", last_cell).fixed(90.0),
        Column::new("avg", "Avg", avg_cell)
            .fixed(90.0)
            .sortable(by_avg),
        Column::new("best", "Best", best_cell).fixed(90.0),
        Column::new("worst", "Worst", worst_cell).fixed(90.0),
        Column::new("stdev", "Jitter", stdev_cell).fixed(90.0),
    ]
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn hop(ttl: u8, address: Option<IpAddr>, loss_pct: f64, avg: Option<f64>) -> HopStat {
        HopStat {
            ttl,
            address,
            sent: 10,
            received: 10,
            loss_pct,
            rtt_min_ms: avg,
            rtt_avg_ms: avg,
            rtt_max_ms: avg,
            jitter_ms: avg,
            last_rtt_ms: None,
            enrichment: None,
        }
    }

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
    }

    #[test]
    fn rows_read_unknown_for_missing_values_and_mark_the_blamed_hop() {
        let blamed = HopRef {
            ttl: 2,
            address: ip(2),
            enrichment: None,
        };
        let rows = HopRow::rows(
            &[hop(2, ip(2), 60.0, Some(4.0)), hop(1, None, 100.0, None)],
            Some(&blamed),
        );
        assert_eq!(rows[0].ttl, 1, "ordered by ttl");
        assert_eq!(rows[0].host, "unknown");
        assert_eq!(rows[0].avg, "unknown");
        assert_eq!(rows[0].last, "unknown");
        assert_eq!(rows[0].severity, HopSeverity::Unknown);
        assert!(rows[1].blamed);
        assert_eq!(rows[1].severity, HopSeverity::Danger);
        assert_eq!(rows[1].loss, "60%");
    }

    #[test]
    fn unknown_averages_sort_last() {
        let a = HopRow::new(&hop(1, ip(1), 0.0, None), None);
        let b = HopRow::new(&hop(2, ip(2), 0.0, Some(1.0)), None);
        assert_eq!(by_avg(&b, &a), Ordering::Less);
    }
}
