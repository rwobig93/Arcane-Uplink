//! Table rows for the network screen.
//!
//! Table cells are plain functions of their row, so every row carries its display text already
//! formatted for the current rate unit and data availability, plus the raw values to sort by.
//! Unknown values stay unknown: they read "unknown" and sort before every known value.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use iced::widget::text::Wrapping;
use iced::widget::{container, text};
use iced::Element;
use uplink_core::net_guard::classify;
use uplink_proto::network::{AppTraffic, FlowStat};

use super::geoip::{NO_DATABASE, NO_DATABASE_TOOLTIP};
use super::lib::aggregate_by_host::HostAggregate;
use super::lib::degraded_labels::NetworkDataAvailability;
use super::lib::encrypted_dns::{host_label, host_source_label};
use super::lib::live_activity::{app_idle_secs, flow_idle_secs, flow_row_id, format_rate_or_idle};
use super::lib::targets::{AppTarget, HostTarget};
use super::Message;
use crate::config::NetworkRateUnit;
use crate::format::{format_size, UNKNOWN};
use crate::kit::ellipsis::Ellipsis;
use crate::kit::hover_label::{HoverLabel, Position};
use crate::kit::table::Column;

const CELL_TEXT: f32 = 13.0;

pub(super) fn cell<'a, M: 'a>(value: &'a str) -> Element<'a, M> {
    Ellipsis::new(value, CELL_TEXT).view()
}

/// Declares a cell function showing a string field.
macro_rules! str_cell {
    ($name:ident, $row:ty, $field:ident) => {
        fn $name(row: &$row) -> Element<'_, Message> {
            cell(&row.$field)
        }
    };
}

/// Declares a cell function showing a numeric field.
macro_rules! num_cell {
    ($name:ident, $row:ty, $field:ident) => {
        fn $name(row: &$row) -> Element<'_, Message> {
            Ellipsis::new(row.$field.to_string(), CELL_TEXT).view()
        }
    };
}

str_cell!(live_name, LiveRow, name);
str_cell!(live_service, LiveRow, service);
str_cell!(live_up, LiveRow, up);
str_cell!(live_down, LiveRow, down);
str_cell!(live_total, LiveRow, total);
num_cell!(live_connections, LiveRow, connections);

str_cell!(host_total, HostRow, bytes);
num_cell!(host_apps, HostRow, apps);
num_cell!(host_connections, HostRow, connections);

str_cell!(endpoint_ip, EndpointRow, ip);
num_cell!(endpoint_port, EndpointRow, port);
str_cell!(endpoint_protocol, EndpointRow, protocol);
str_cell!(endpoint_up, EndpointRow, up);
str_cell!(endpoint_down, EndpointRow, down);
str_cell!(endpoint_sent, EndpointRow, sent);
str_cell!(endpoint_received, EndpointRow, received);
num_cell!(endpoint_connections, EndpointRow, connections);

fn host_name(row: &HostRow) -> Element<'_, Message> {
    host_cell(&row.host, row.encrypted_dns, None)
}

fn endpoint_host(row: &EndpointRow) -> Element<'_, Message> {
    host_cell(&row.host, row.encrypted_dns, Some(row.host_source))
}

fn endpoint_asn(row: &EndpointRow) -> Element<'_, Message> {
    enrichment_cell(&row.asn, row.no_database)
}

fn endpoint_country(row: &EndpointRow) -> Element<'_, Message> {
    enrichment_cell(&row.country, row.no_database)
}

/// An ASN or country value; the "no database" marker explains itself on hover.
pub(super) fn enrichment_cell<'a, M: 'a>(value: &'a str, no_database: bool) -> Element<'a, M> {
    if !no_database {
        return cell(value);
    }
    // Its own tooltip explains the marker, so the text carries no second one.
    let marker = text(value).size(CELL_TEXT).wrapping(Wrapping::None);
    HoverLabel::styled(marker, NO_DATABASE_TOOLTIP, container::rounded_box)
        .position(Position::Bottom)
        .into()
}

pub(super) fn compare_text(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// Orders known values; unknown (`None`) rows are kept last by the column, not by this.
pub(super) fn compare_opt<T: PartialOrd>(a: &Option<T>, b: &Option<T>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(a), Some(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
    }
}

/// Sort value for a rate column: `None` exactly when the cell shows "Idle for N s" or "unknown", so
/// those rows never sort as if they were the quietest app.
fn rate_sort_value(
    value: Option<f64>,
    idle_secs: Option<u32>,
    availability: &NetworkDataAvailability,
) -> Option<f64> {
    if !availability.byte_counts_available || idle_secs.is_some() {
        return None;
    }
    value
}

pub(super) fn total_bytes(
    sent: Option<u64>,
    recv: Option<u64>,
    availability: &NetworkDataAvailability,
) -> Option<u64> {
    if !availability.byte_counts_available {
        return None;
    }
    Some(sent?.saturating_add(recv?))
}

/// One app in the live table.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRow {
    pub app_id: String,
    pub name: String,
    pub service: String,
    pub up: String,
    pub down: String,
    pub total: String,
    pub connections: u32,
    pub app_target: Arc<AppTarget>,
    up_sort: Option<f64>,
    down_sort: Option<f64>,
    total_sort: Option<u64>,
}

impl LiveRow {
    pub fn key(&self) -> &str {
        &self.app_id
    }

    /// The text the table filter matches: the app name and its service label.
    pub fn search_text(&self) -> String {
        format!("{} {}", self.name, self.service)
    }

    pub fn build(
        apps: &[AppTraffic],
        flows: &[FlowStat],
        availability: &NetworkDataAvailability,
        unit: NetworkRateUnit,
    ) -> Vec<Self> {
        let mut by_app: HashMap<&str, Vec<&FlowStat>> = HashMap::new();
        for flow in flows {
            by_app
                .entry(flow.app.app_identity_id.as_str())
                .or_default()
                .push(flow);
        }
        apps.iter()
            .map(|app| {
                let id = app.app.app_identity_id.as_str();
                let idle = by_app
                    .get(id)
                    .and_then(|f| app_idle_secs(f.iter().copied()));
                let total = total_bytes(app.bytes_sent, app.bytes_recv, availability);
                Self {
                    app_id: app.app.app_identity_id.clone(),
                    name: app.app.display_name.clone(),
                    service: service_label(app),
                    up: format_rate_or_idle(app.tx_bps, idle, availability, unit),
                    down: format_rate_or_idle(app.rx_bps, idle, availability, unit),
                    total: total.map_or_else(|| UNKNOWN.to_owned(), |t| format_size(Some(t))),
                    connections: app.active_flows,
                    app_target: Arc::new(AppTarget::from_app_ref(&app.app)),
                    up_sort: rate_sort_value(app.tx_bps, idle, availability),
                    down_sort: rate_sort_value(app.rx_bps, idle, availability),
                    total_sort: total,
                }
            })
            .collect()
    }

    pub fn columns() -> Vec<Column<Self, Message>> {
        vec![
            Column::new("name", "App", live_name)
                .fill(3)
                .sortable(|a, b| compare_text(&a.name, &b.name)),
            Column::new("service", "Service", live_service)
                .fill(3)
                .sortable(|a, b| compare_text(&a.service, &b.service)),
            Column::new("up", "Upload speed", live_up)
                .fill(2)
                .sortable_unknown_last(
                    |r| r.up_sort.is_none(),
                    |a, b| compare_opt(&a.up_sort, &b.up_sort),
                ),
            Column::new("down", "Download speed", live_down)
                .fill(2)
                .sortable_unknown_last(
                    |r| r.down_sort.is_none(),
                    |a, b| compare_opt(&a.down_sort, &b.down_sort),
                ),
            Column::new("total", "Total data", live_total)
                .fill(2)
                .sortable_unknown_last(
                    |r| r.total_sort.is_none(),
                    |a, b| compare_opt(&a.total_sort, &b.total_sort),
                ),
            Column::new("connections", "Connections", live_connections)
                .fill(2)
                .sortable(|a, b| a.connections.cmp(&b.connections)),
        ]
    }
}

fn service_label(app: &AppTraffic) -> String {
    if !app.app.services.is_empty() {
        return app.app.services.join(", ");
    }
    app.app
        .systemd_unit
        .clone()
        .filter(|unit| !unit.is_empty())
        // An app that is no service has nothing unknown about it.
        .unwrap_or_else(|| "-".to_owned())
}

/// One remote host in the by-host table.
#[derive(Debug, Clone, PartialEq)]
pub struct HostRow {
    pub key: String,
    pub host: String,
    pub encrypted_dns: bool,
    pub apps: usize,
    pub bytes: String,
    pub connections: u64,
    /// The server by address; the port stays unset because the row covers every port.
    pub host_target: Arc<HostTarget>,
    bytes_sort: Option<u64>,
}

impl HostRow {
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn build(hosts: &[HostAggregate], availability: &NetworkDataAvailability) -> Vec<Self> {
        hosts
            .iter()
            .map(|host| {
                let total = total_bytes(host.bytes_sent, host.bytes_recv, availability);
                Self {
                    key: host.key.to_string(),
                    host: host.host_label.clone(),
                    encrypted_dns: host.encrypted_dns,
                    apps: host.app_identity_ids.len(),
                    bytes: total.map_or_else(|| UNKNOWN.to_owned(), |t| format_size(Some(t))),
                    connections: host.connection_count,
                    host_target: Arc::new(HostTarget {
                        port: None,
                        ..HostTarget::from_remote(&host.remote)
                    }),
                    bytes_sort: total,
                }
            })
            .collect()
    }

    pub fn columns() -> Vec<Column<Self, Message>> {
        vec![
            Column::new("host", "Remote server", host_name)
                .fill(4)
                .sortable(|a, b| compare_text(&a.host, &b.host)),
            Column::new("apps", "Apps", host_apps)
                .fill(1)
                .sortable(|a, b| a.apps.cmp(&b.apps)),
            Column::new("bytes", "Total data", host_total)
                .fill(2)
                .sortable_unknown_last(
                    |r| r.bytes_sort.is_none(),
                    |a, b| compare_opt(&a.bytes_sort, &b.bytes_sort),
                ),
            Column::new("connections", "Connections", host_connections)
                .fill(2)
                .sortable(|a, b| a.connections.cmp(&b.connections)),
        ]
    }
}

/// Host text, or a "name hidden (encrypted DNS)" pill when the destination has no DNS record.
pub(super) fn host_cell<'a, M: 'a>(
    label: &'a str,
    encrypted: bool,
    source: Option<&'a str>,
) -> Element<'a, M> {
    if encrypted {
        return container(Ellipsis::new(label, CELL_TEXT - 1.0).view())
            .padding([1, 8])
            .style(container::rounded_box)
            .into();
    }
    match source {
        Some(source) => Ellipsis::new(format!("{label} ({source})"), CELL_TEXT).view(),
        None => cell(label),
    }
}

/// One flow in an endpoint detail table.
#[derive(Debug, Clone, PartialEq)]
pub struct EndpointRow {
    pub id: String,
    pub ip: String,
    pub host: String,
    pub host_source: &'static str,
    pub encrypted_dns: bool,
    pub asn: String,
    pub country: String,
    /// ASN and country are blank because the GeoIP database is missing, not because the
    /// address has no entry.
    pub no_database: bool,
    pub port: u16,
    pub protocol: &'static str,
    pub up: String,
    pub down: String,
    pub sent: String,
    pub received: String,
    pub connections: u64,
    /// What a context menu acts on; `None` for the cluster rows of the map table.
    pub app_target: Option<Arc<AppTarget>>,
    pub host_target: Option<Arc<HostTarget>>,
}

impl EndpointRow {
    pub fn key(&self) -> &str {
        &self.id
    }

    pub fn build<'a>(
        flows: impl IntoIterator<Item = &'a FlowStat>,
        availability: &NetworkDataAvailability,
        unit: NetworkRateUnit,
        geoip_missing: bool,
    ) -> Vec<Self> {
        flows
            .into_iter()
            .map(|flow| {
                let label = host_label(&flow.remote);
                let idle = flow_idle_secs(flow);
                let asn = flow.remote.asn.as_ref().map(|asn| match &asn.org {
                    Some(org) => format!("AS{} ({org})", asn.number),
                    None => format!("AS{}", asn.number),
                });
                let country = flow
                    .remote
                    .geo
                    .as_ref()
                    .and_then(|geo| geo.country_code.clone());
                // Private and reserved addresses have no entry in any database, so only
                // routable ones get the marker.
                let no_database = geoip_missing
                    && (asn.is_none() || country.is_none())
                    && classify(flow.remote.ip).is_global();
                let blank = if no_database { NO_DATABASE } else { UNKNOWN };
                Self {
                    id: flow_row_id(flow),
                    ip: flow.remote.ip.to_string(),
                    host: label.text,
                    host_source: host_source_label(flow.remote.host_source),
                    encrypted_dns: label.encrypted,
                    asn: asn.unwrap_or_else(|| blank.to_owned()),
                    country: country.unwrap_or_else(|| blank.to_owned()),
                    no_database,
                    port: flow.remote.port,
                    protocol: flow.transport.label(),
                    up: format_rate_or_idle(flow.tx_bps, idle, availability, unit),
                    down: format_rate_or_idle(flow.rx_bps, idle, availability, unit),
                    sent: availability.format_value(flow.bytes_sent, |v| format_size(Some(v))),
                    received: availability.format_value(flow.bytes_recv, |v| format_size(Some(v))),
                    connections: flow.connection_count,
                    app_target: Some(Arc::new(AppTarget::from_app_ref(&flow.app))),
                    host_target: Some(Arc::new(HostTarget::from_remote(&flow.remote))),
                }
            })
            .collect()
    }

    pub fn columns() -> Vec<Column<Self, Message>> {
        vec![
            Column::new("ip", "Remote IP", endpoint_ip).fill(3),
            Column::new("host", "Host", endpoint_host).fill(4),
            Column::new("asn", "Network owner (ASN)", endpoint_asn).fill(3),
            Column::new("country", "Country", endpoint_country).fill(2),
            Column::new("port", "Port", endpoint_port).fill(1),
            Column::new("transport", "Protocol", endpoint_protocol).fill(1),
            Column::new("up", "Upload speed", endpoint_up).fill(2),
            Column::new("down", "Download speed", endpoint_down).fill(2),
            Column::new("sent", "Data sent", endpoint_sent).fill(2),
            Column::new("received", "Data received", endpoint_received).fill(2),
            Column::new("connections", "Connections", endpoint_connections).fill(2),
        ]
    }
}

#[cfg(test)]
mod tests {
    /// Width of a page's content in a 1280 px window with the sidebar open.
    const CONTENT_AT_1280: f32 = 1280.0 - 220.0 - 32.0;

    #[test]
    fn history_and_remote_server_headers_do_not_overlap_at_1280() {
        use crate::features::network::map::entry_columns;
        use crate::kit::table::assert_headers_do_not_overlap;

        for width in [CONTENT_AT_1280, 640.0] {
            assert_headers_do_not_overlap(&super::HostRow::columns(), width, |_| {
                super::Message::Tab(0)
            });
            assert_headers_do_not_overlap(&entry_columns::<()>(true), width, |_| ());
        }
    }

    use uplink_proto::network::{CollectionMode, HostSource, NetworkCapabilities, RemoteEndpoint};

    use super::super::lib::aggregate_by_host::{aggregate_flows_by_host, tests::flow};
    use super::*;
    use crate::kit::search_field::matches;

    fn availability(byte_counts: bool) -> NetworkDataAvailability {
        NetworkDataAvailability::derive(Some(&NetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: byte_counts,
            all_processes_visible: true,
            dns_names_available: true,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: None,
            geoip: Default::default(),
        }))
    }

    fn app(flow: &FlowStat, tx: Option<f64>, sent: Option<u64>, recv: Option<u64>) -> AppTraffic {
        AppTraffic {
            app: flow.app.clone(),
            tx_bps: tx,
            rx_bps: tx,
            bytes_sent: sent,
            bytes_recv: recv,
            active_flows: 1,
        }
    }

    #[test]
    fn live_rows_show_rates_totals_and_the_service_fallback() {
        let f = flow();
        let rows = LiveRow::build(
            &[app(&f, Some(2048.0), Some(1024), Some(1024))],
            &[f],
            &availability(true),
            NetworkRateUnit::Bytes,
        );
        assert_eq!(rows[0].up, "2.0 KiB/s");
        assert_eq!(rows[0].total, "2.0 KiB");
        assert_eq!(rows[0].service, "-");
    }

    #[test]
    fn a_two_term_filter_matches_only_the_app_and_service_it_names() {
        let f = flow();
        let mut chrome = app(&f, Some(1.0), Some(1), Some(1));
        chrome.app.display_name = "Chrome".into();
        chrome.app.services = vec!["web-proxy".into()];
        let mut chrome_helper = app(&f, Some(1.0), Some(1), Some(1));
        chrome_helper.app.display_name = "Chrome Helper".into();
        chrome_helper.app.services = vec!["sshd".into()];
        let rows = LiveRow::build(
            &[chrome, chrome_helper],
            &[f],
            &availability(true),
            NetworkRateUnit::Bytes,
        );
        assert!(rows[0].search_text().contains("Chrome"));
        assert!(rows[0].search_text().contains("web-proxy"));

        let hits: Vec<&str> = rows
            .iter()
            .filter(|row| matches("chrome web", &row.search_text()))
            .map(|row| row.name.as_str())
            .collect();
        assert_eq!(hits, ["Chrome"]);
    }

    #[test]
    fn degraded_mode_shows_unknown_never_zero() {
        let f = flow();
        let rows = LiveRow::build(
            &[app(&f, Some(0.0), Some(0), Some(0))],
            &[f],
            &availability(false),
            NetworkRateUnit::Bits,
        );
        assert_eq!(rows[0].up, "unknown");
        assert_eq!(rows[0].down, "unknown");
        assert_eq!(rows[0].total, "unknown");
        assert_eq!(rows[0].total_sort, None);
    }

    #[test]
    fn an_idle_app_reads_idle_and_sorts_as_unknown() {
        let mut f = flow();
        f.idle_secs = Some(9);
        let rows = LiveRow::build(
            &[app(&f, Some(0.0), Some(1), Some(1))],
            &[f],
            &availability(true),
            NetworkRateUnit::Bits,
        );
        assert_eq!(rows[0].up, "Idle for 9 s");
        assert_eq!(rows[0].up_sort, None);
    }

    #[test]
    fn unknown_rates_sort_last_in_both_directions() {
        use crate::kit::table::{TableMessage, TableState};

        let f = flow();
        let apps = [
            app(&f, None, Some(1), Some(1)),
            app(&f, Some(5.0), Some(1), Some(1)),
            app(&f, Some(9.0), Some(1), Some(1)),
        ];
        let rows = LiveRow::build(&apps, &[f], &availability(true), NetworkRateUnit::Bytes);
        let columns = LiveRow::columns();
        let mut state = TableState::default();

        state.update(TableMessage::Sort("up"), &rows, &columns);
        assert_eq!(state.order(), [1, 2, 0]);
        state.update(TableMessage::Sort("up"), &rows, &columns);
        assert_eq!(state.order(), [2, 1, 0]);
    }

    #[test]
    fn comparator_orders_unknown_before_known() {
        assert_eq!(compare_opt(&None, &Some(0.0)), Ordering::Less);
        assert_eq!(compare_opt(&Some(1.0), &None), Ordering::Greater);
        assert_eq!(compare_opt::<f64>(&None, &None), Ordering::Equal);
    }

    #[test]
    fn host_rows_total_bytes_or_unknown() {
        let f = flow();
        let hosts = aggregate_flows_by_host(std::slice::from_ref(&f));
        let rows = HostRow::build(&hosts, &availability(true));
        assert_eq!(rows[0].bytes, "300 B");
        assert!(!rows[0].encrypted_dns);

        let mut unknown = f;
        unknown.bytes_sent = None;
        let rows = HostRow::build(&aggregate_flows_by_host(&[unknown]), &availability(true));
        assert_eq!(rows[0].bytes, "unknown");
    }

    #[test]
    fn endpoint_rows_label_enrichment_and_encryption() {
        let f = flow();
        let rows = EndpointRow::build([&f], &availability(true), NetworkRateUnit::Bits, false);
        assert_eq!(rows[0].asn, "unknown");
        assert_eq!(rows[0].country, "unknown");
        assert_eq!(rows[0].protocol, "tcp");
        assert_eq!(rows[0].host_source, "from DNS");
        assert!(!rows[0].encrypted_dns);
        assert!(!rows[0].no_database);
    }

    fn remote(ip: &str) -> FlowStat {
        let mut f = flow();
        f.remote = RemoteEndpoint::new(ip.parse().unwrap(), 443, None, HostSource::None);
        f
    }

    #[test]
    fn a_public_address_without_a_database_is_marked() {
        let f = remote("8.8.8.8");
        let rows = EndpointRow::build([&f], &availability(true), NetworkRateUnit::Bits, true);
        assert_eq!(rows[0].asn, "no database");
        assert_eq!(rows[0].country, "no database");
        assert!(rows[0].no_database);
    }

    #[test]
    fn private_addresses_never_get_the_marker() {
        for ip in ["192.168.1.5", "10.0.0.1", "127.0.0.1", "fe80::1", "fd00::1"] {
            let f = remote(ip);
            let rows = EndpointRow::build([&f], &availability(true), NetworkRateUnit::Bits, true);
            assert_eq!(rows[0].asn, "unknown", "{ip}");
            assert!(!rows[0].no_database, "{ip}");
        }
    }

    #[test]
    fn a_lookup_miss_with_a_database_stays_unknown() {
        let f = remote("8.8.8.8");
        let rows = EndpointRow::build([&f], &availability(true), NetworkRateUnit::Bits, false);
        assert_eq!(rows[0].asn, "unknown");
        assert_eq!(rows[0].country, "unknown");
    }
}
