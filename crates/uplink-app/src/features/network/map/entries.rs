//! The table under the map: one row per flow of every plotted endpoint (or one row per region
//! once the map clusters), built from the same [`MapModel`] the canvas draws so the two cannot
//! disagree.

use std::collections::HashSet;
use std::sync::Arc;

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Length};
use uplink_proto::network::FlowStat;

use super::endpoints::endpoint_id;
use super::model::MapModel;
use super::Message;
use crate::config::NetworkRateUnit;
use crate::features::network::grid::Grid;
use crate::features::network::lib::degraded_labels::NetworkDataAvailability;
use crate::features::network::lib::targets::{AppTarget, HostTarget};
use crate::features::network::rows::{
    cell, compare_opt, compare_text, enrichment_cell, host_cell, total_bytes, EndpointRow,
};
use crate::format::{format_size, UNKNOWN};
use crate::kit::ellipsis::Ellipsis;
use crate::kit::empty_state::EmptyState;
use crate::kit::panel::Panel;
use crate::kit::search_field::{matches, SearchField};
use crate::kit::table::{Column, SortDirection, TableKey, TableMessage};
use crate::theme::Palette;

const TABLE_HEIGHT: f32 = 330.0;
const CELL_TEXT: f32 = 13.0;
/// App names listed on a cluster row before the rest collapse into "+N more".
const CLUSTER_APPS: usize = 3;
const DEFAULT_SORT: &str = "total";

/// What the rows depend on besides the flows themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryInputs {
    pub availability: NetworkDataAvailability,
    pub unit: NetworkRateUnit,
    pub geoip_missing: bool,
}

/// One row of the map table.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntryRow {
    pub endpoint: EndpointRow,
    pub app: String,
    /// The map marker the row belongs to; every row of one endpoint shares it.
    pub marker_id: String,
    pub clustered: bool,
    /// What a context menu acts on; `None` for cluster rows, which stand for many apps.
    pub app_target: Option<Arc<AppTarget>>,
    pub host_target: Option<Arc<HostTarget>>,
    key: String,
    total: String,
    total_sort: Option<u64>,
    sent_sort: Option<u64>,
    received_sort: Option<u64>,
}

impl MapEntryRow {
    pub fn key(&self) -> &str {
        &self.key
    }

    fn for_flow(
        flow: &FlowStat,
        endpoint: EndpointRow,
        marker_id: &str,
        inputs: &EntryInputs,
    ) -> Self {
        let sent = availability_gated(flow.bytes_sent, &inputs.availability);
        let received = availability_gated(flow.bytes_recv, &inputs.availability);
        let total = total_bytes(flow.bytes_sent, flow.bytes_recv, &inputs.availability);
        Self {
            key: format!("{marker_id}|{}", endpoint.id),
            app: flow.app.display_name.clone(),
            marker_id: marker_id.to_owned(),
            clustered: false,
            app_target: Some(Arc::new(AppTarget::from_app_ref(&flow.app))),
            host_target: Some(Arc::new(HostTarget::from_remote(&flow.remote))),
            total: size_or_unknown(total),
            total_sort: total,
            sent_sort: sent,
            received_sort: received,
            endpoint,
        }
    }

    /// The text the table filter matches.
    pub fn search_text(&self) -> String {
        let e = &self.endpoint;
        format!(
            "{} {} {} {} {} {}",
            self.app, e.ip, e.host, e.country, e.asn, self.marker_id
        )
    }
}

/// Every row of one displayed set, with the counts the panel reports.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EntrySet {
    pub rows: Vec<MapEntryRow>,
    /// Servers plotted on the map: endpoints, or the endpoints behind the clusters.
    pub servers: usize,
    /// Distinct servers with no known location, which the map cannot show.
    pub unplaced: usize,
    pub clustered: bool,
    pub markers: HashSet<String>,
}

impl EntrySet {
    pub fn build(flows: &[FlowStat], model: &MapModel, inputs: &EntryInputs) -> Self {
        let mut rows = Vec::new();
        let mut placed = HashSet::new();
        for marker in &model.markers {
            let members: Vec<&FlowStat> =
                marker.flows.iter().filter_map(|&i| flows.get(i)).collect();
            placed.extend(marker.flows.iter().copied());
            if marker.clustered {
                rows.push(cluster_row(marker, &members, inputs));
                continue;
            }
            let details = EndpointRow::build(
                members.iter().copied(),
                &inputs.availability,
                inputs.unit,
                inputs.geoip_missing,
            );
            rows.extend(
                members.iter().zip(details).map(|(flow, endpoint)| {
                    MapEntryRow::for_flow(flow, endpoint, &marker.id, inputs)
                }),
            );
        }
        let unplaced: HashSet<String> = flows
            .iter()
            .enumerate()
            .filter(|(index, _)| !placed.contains(index))
            .map(|(_, flow)| endpoint_id(&flow.remote))
            .collect();
        Self {
            rows,
            servers: model.endpoint_count,
            unplaced: unplaced.len(),
            clustered: model.clustered,
            markers: model.markers.iter().map(|m| m.id.clone()).collect(),
        }
    }
}

/// One row per flow, without a map: the rows of a recorded range listed on their own.
pub fn flow_rows(flows: &[FlowStat], inputs: &EntryInputs) -> Vec<MapEntryRow> {
    let details = EndpointRow::build(
        flows,
        &inputs.availability,
        inputs.unit,
        inputs.geoip_missing,
    );
    flows
        .iter()
        .zip(details)
        .map(|(flow, endpoint)| {
            MapEntryRow::for_flow(flow, endpoint, &endpoint_id(&flow.remote), inputs)
        })
        .collect()
}

fn availability_gated(value: Option<u64>, availability: &NetworkDataAvailability) -> Option<u64> {
    value.filter(|_| availability.byte_counts_available)
}

fn size_or_unknown(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| UNKNOWN.to_owned(), |b| format_size(Some(b)))
}

fn cluster_row(
    marker: &super::model::Marker,
    members: &[&FlowStat],
    inputs: &EntryInputs,
) -> MapEntryRow {
    let mut names: Vec<&str> = Vec::new();
    for flow in members {
        let name = flow.app.display_name.as_str();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut app = names
        .iter()
        .take(CLUSTER_APPS)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > CLUSTER_APPS {
        app.push_str(&format!(" +{} more", names.len() - CLUSTER_APPS));
    }
    let total = marker
        .bytes
        .filter(|_| inputs.availability.byte_counts_available);
    let servers = format!(
        "{} server{}",
        marker.endpoints,
        if marker.endpoints == 1 { "" } else { "s" }
    );
    MapEntryRow {
        endpoint: EndpointRow {
            id: marker.id.clone(),
            ip: servers,
            host: marker.region_label.clone(),
            host_source: "",
            encrypted_dns: false,
            asn: String::new(),
            country: String::new(),
            no_database: false,
            port: 0,
            protocol: "",
            up: String::new(),
            down: String::new(),
            sent: String::new(),
            received: String::new(),
            connections: marker.connections,
            app_target: None,
            host_target: None,
        },
        app,
        marker_id: marker.id.clone(),
        clustered: true,
        app_target: None,
        host_target: None,
        key: marker.id.clone(),
        total: size_or_unknown(total),
        total_sort: total,
        sent_sort: None,
        received_sort: None,
    }
}

fn app_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.app)
}

fn ip_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.endpoint.ip)
}

fn host_name_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    let source = (!row.clustered).then_some(row.endpoint.host_source);
    host_cell(&row.endpoint.host, row.endpoint.encrypted_dns, source)
}

fn asn_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    enrichment_cell(&row.endpoint.asn, row.endpoint.no_database)
}

fn country_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    enrichment_cell(&row.endpoint.country, row.endpoint.no_database)
}

fn port_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    if row.clustered {
        return cell("");
    }
    Ellipsis::new(row.endpoint.port.to_string(), CELL_TEXT).view()
}

fn protocol_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(row.endpoint.protocol)
}

fn up_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.endpoint.up)
}

fn down_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.endpoint.down)
}

fn total_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.total)
}

fn sent_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.endpoint.sent)
}

fn received_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    cell(&row.endpoint.received)
}

fn connections_cell<M: 'static>(row: &MapEntryRow) -> Element<'_, M> {
    text(row.endpoint.connections.to_string())
        .size(CELL_TEXT)
        .into()
}

/// Columns for a live map (with speeds) or a recorded one (speeds are window averages there,
/// so they are left out).
pub fn columns<M: 'static>(historical: bool) -> Vec<Column<MapEntryRow, M>> {
    let mut columns = vec![
        Column::new("app", "App", app_cell)
            .fill(3)
            .sortable(|a, b| compare_text(&a.app, &b.app)),
        Column::new("ip", "Remote IP", ip_cell)
            .fill(3)
            .sortable(|a, b| compare_text(&a.endpoint.ip, &b.endpoint.ip)),
        Column::new("host", "Host", host_name_cell)
            .fill(4)
            .sortable(|a, b| compare_text(&a.endpoint.host, &b.endpoint.host)),
        Column::new("asn", "Network owner (ASN)", asn_cell).fill(3),
        Column::new("country", "Country", country_cell)
            .fill(2)
            .sortable(|a, b| compare_text(&a.endpoint.country, &b.endpoint.country)),
        Column::new("port", "Port", port_cell)
            .fill(1)
            .sortable(|a, b| a.endpoint.port.cmp(&b.endpoint.port)),
        Column::new("transport", "Protocol", protocol_cell).fill(1),
    ];
    if !historical {
        columns.push(Column::new("up", "Upload speed", up_cell).fill(2));
        columns.push(Column::new("down", "Download speed", down_cell).fill(2));
    }
    columns.push(
        Column::new(DEFAULT_SORT, "Total data", total_cell)
            .fill(2)
            .sortable_unknown_last(
                |r| r.total_sort.is_none(),
                |a, b| compare_opt(&a.total_sort, &b.total_sort),
            ),
    );
    columns.push(
        Column::new("sent", "Data sent", sent_cell)
            .fill(2)
            .sortable_unknown_last(
                |r| r.sent_sort.is_none(),
                |a, b| compare_opt(&a.sent_sort, &b.sent_sort),
            ),
    );
    columns.push(
        Column::new("received", "Data received", received_cell)
            .fill(2)
            .sortable_unknown_last(
                |r| r.received_sort.is_none(),
                |a, b| compare_opt(&a.received_sort, &b.received_sort),
            ),
    );
    columns.push(
        Column::new("connections", "Connections", connections_cell)
            .fill(2)
            .sortable(|a, b| a.endpoint.connections.cmp(&b.endpoint.connections)),
    );
    columns
}

/// The table, its filter and the counts shown above it.
pub struct MapEntries {
    grid: Grid<MapEntryRow, Message>,
    filter: String,
    set: EntrySet,
    shown: usize,
    historical: bool,
    inputs: Option<EntryInputs>,
}

impl std::fmt::Debug for MapEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapEntries")
            .field("rows", &self.set.rows.len())
            .field("shown", &self.shown)
            .field("historical", &self.historical)
            .finish_non_exhaustive()
    }
}

impl Default for MapEntries {
    fn default() -> Self {
        let mut grid = Grid::new(
            columns(false),
            MapEntryRow::key,
            Message::Table,
            TABLE_HEIGHT,
            "No servers with a known location",
        )
        .with_row_context();
        grid.sort_by(DEFAULT_SORT, SortDirection::Descending);
        Self {
            grid,
            filter: String::new(),
            set: EntrySet::default(),
            shown: 0,
            historical: false,
            inputs: None,
        }
    }
}

impl MapEntries {
    pub fn is_historical(&self) -> bool {
        self.historical
    }

    pub fn inputs(&self) -> Option<&EntryInputs> {
        self.inputs.as_ref()
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
    }

    pub fn has_marker(&self, id: &str) -> bool {
        self.set.markers.contains(id)
    }

    /// Replaces the rows with those of `flows`. Selection stays on its row while that row is
    /// still displayed; the caller clears it when the mode changed.
    pub fn rebuild(&mut self, flows: &[FlowStat], historical: bool, inputs: EntryInputs) {
        if historical != self.historical {
            self.grid.set_columns(columns(historical));
            self.historical = historical;
        }
        self.inputs = Some(inputs);
        let model = MapModel::build(flows, None);
        self.set = EntrySet::build(flows, &model, &inputs);
        self.apply_filter();
    }

    /// Re-applies the filter to the rows of the last rebuild.
    pub fn apply_filter(&mut self) {
        let rows: Vec<MapEntryRow> = self
            .set
            .rows
            .iter()
            .filter(|row| matches(&self.filter, &row.search_text()))
            .cloned()
            .collect();
        self.shown = rows.len();
        self.grid.set_rows(rows);
    }

    pub fn update(&mut self, message: TableMessage) -> iced::Task<Message> {
        self.grid.update(message)
    }

    /// The row a table message names, in the order the rows were last set.
    pub fn row(&self, index: usize) -> Option<&MapEntryRow> {
        self.grid.row(index)
    }

    pub fn navigate(&mut self, key: TableKey) -> iced::Task<Message> {
        self.grid.navigate(key)
    }

    /// Marker of the row the user picked.
    pub fn selected_marker(&self) -> Option<&str> {
        self.grid.selected_row().map(|row| row.marker_id.as_str())
    }

    /// The first row of the marker with `id`.
    pub fn marker_row(&self, id: &str) -> Option<&MapEntryRow> {
        self.set.rows.iter().find(|row| row.marker_id == id)
    }

    /// Selects the first row of `marker` and scrolls to it.
    pub fn select_marker(&mut self, marker: &str) -> iced::Task<Message> {
        let key = self
            .set
            .rows
            .iter()
            .find(|row| row.marker_id == marker)
            .map(|row| row.key.clone());
        match key {
            Some(key) => self.grid.select_key(&key),
            None => {
                self.grid.clear_selection();
                iced::Task::none()
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.grid.clear_selection();
    }

    fn summary(&self) -> String {
        let servers = self.set.servers;
        let noun = if servers == 1 { "server" } else { "servers" };
        let mut line = if self.set.clustered {
            format!("{servers} {noun} in {} regions", self.set.markers.len())
        } else {
            format!("{servers} {noun}")
        };
        if !self.filter.trim().is_empty() {
            line.push_str(&format!(
                " - {} of {} rows match",
                self.shown,
                self.set.rows.len()
            ));
        }
        if self.set.unplaced > 0 {
            line.push_str(&format!(
                " - {} not placed (no location)",
                self.set.unplaced
            ));
        }
        line
    }

    pub fn view<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let table: Element<'a, Message> = if self.shown == 0 && !self.set.rows.is_empty() {
            EmptyState::new("No matches")
                .description("No server on the map matches the filter.")
                .view(p)
        } else {
            self.grid.view(p)
        };
        let controls = row![
            text(self.summary())
                .size(13)
                .color(p.text_secondary)
                .width(Length::Fill),
            SearchField::new(
                "Filter by app, host, IP or country",
                &self.filter,
                Message::Filter
            )
            .width(320)
            .view(p),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        Panel::new(column![controls, table].spacing(10))
            .title("Servers on the map")
            .width(Length::Fill)
            .view(p)
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{EndpointAsn, RemoteEndpoint};

    use super::super::endpoints::tests::{flow, geo, remote};
    use super::super::model::MapModel;
    use super::*;
    use crate::features::network::lib::endpoint_aggregation::MAP_ENDPOINT_CAP;

    fn inputs() -> EntryInputs {
        EntryInputs {
            availability: NetworkDataAvailability {
                byte_counts_available: true,
                all_processes_visible: true,
                byte_counts_label: None,
                visibility_label: None,
            },
            unit: NetworkRateUnit::Bytes,
            geoip_missing: false,
        }
    }

    fn located(ip: &str, port: u16) -> RemoteEndpoint {
        RemoteEndpoint {
            ip: ip.parse().expect("ip"),
            port,
            geo: geo(Some(59.0), Some(18.0), Some("SE")),
            ..remote()
        }
    }

    fn app_flow(endpoint: RemoteEndpoint, app: &str, sent: u64, recv: u64) -> FlowStat {
        let mut f = flow(endpoint);
        f.app.app_identity_id = app.into();
        f.app.display_name = app.into();
        f.bytes_sent = Some(sent);
        f.bytes_recv = Some(recv);
        f
    }

    fn entries(flows: &[FlowStat]) -> MapEntries {
        let mut entries = MapEntries::default();
        entries.rebuild(flows, false, inputs());
        entries
    }

    #[test]
    fn flow_rows_carry_targets_and_cluster_rows_do_not() {
        let flows = vec![app_flow(located("1.1.1.1", 443), "curl", 10, 20)];
        let set = EntrySet::build(&flows, &MapModel::build(&flows, None), &inputs());
        let row = &set.rows[0];
        assert_eq!(row.app_target.as_ref().unwrap().app_identity_id, "curl");
        assert_eq!(row.host_target.as_ref().unwrap().port, Some(443));

        let many: Vec<FlowStat> = (0..MAP_ENDPOINT_CAP + 5)
            .map(|n| {
                app_flow(
                    located(&format!("20.0.{}.{}", n / 250, n % 250 + 1), 443),
                    "a",
                    1,
                    1,
                )
            })
            .collect();
        let set = EntrySet::build(&many, &MapModel::build(&many, None), &inputs());
        for row in set.rows.iter().filter(|r| r.clustered) {
            assert!(row.app_target.is_none() && row.host_target.is_none());
        }
    }

    #[test]
    fn rows_are_the_member_flows_of_the_plotted_markers() {
        let flows = vec![
            app_flow(located("1.1.1.1", 443), "curl", 10, 20),
            app_flow(located("1.1.1.1", 443), "firefox", 1, 2),
            app_flow(located("8.8.8.8", 53), "dig", 5, 5),
            flow(remote()),
        ];
        let model = MapModel::build(&flows, None);
        let set = EntrySet::build(&flows, &model, &inputs());
        assert_eq!(set.rows.len(), 3);
        assert_eq!(set.servers, 2);
        assert_eq!(set.unplaced, 1);
        assert!(!set.clustered);
        let shared: Vec<_> = set
            .rows
            .iter()
            .filter(|row| row.marker_id == "1.1.1.1:443")
            .map(|row| row.app.as_str())
            .collect();
        assert_eq!(shared, ["curl", "firefox"]);
        let keys: HashSet<_> = set.rows.iter().map(MapEntryRow::key).collect();
        assert_eq!(
            keys.len(),
            3,
            "keys stay unique when two apps share a server"
        );
    }

    #[test]
    fn past_the_cap_one_row_per_region_cluster() {
        let flows: Vec<FlowStat> = (0..MAP_ENDPOINT_CAP + 10)
            .map(|i| {
                let mut endpoint = located("2.2.2.2", i as u16);
                endpoint.asn = Some(EndpointAsn {
                    number: (i % 2) as u32,
                    org: None,
                });
                app_flow(endpoint, "app", 1, 0)
            })
            .collect();
        let model = MapModel::build(&flows, None);
        let set = EntrySet::build(&flows, &model, &inputs());
        assert!(set.clustered);
        assert_eq!(set.rows.len(), 2);
        assert!(set.rows.iter().all(|row| row.clustered));
        assert!(set.rows[0].endpoint.ip.ends_with("servers"));
        assert_eq!(set.servers, MAP_ENDPOINT_CAP + 10);
    }

    #[test]
    fn default_order_is_total_traffic_descending() {
        let flows = vec![
            app_flow(located("1.1.1.1", 1), "small", 1, 1),
            app_flow(located("2.2.2.2", 2), "big", 1000, 1000),
            app_flow(located("3.3.3.3", 3), "mid", 10, 10),
        ];
        let entries = entries(&flows);
        assert_eq!(entries.grid.len(), 3);
        let mut by_total: Vec<&MapEntryRow> = entries.set.rows.iter().collect();
        by_total.sort_by_key(|row| std::cmp::Reverse(row.total_sort));
        assert_eq!(by_total[0].app, "big");
        assert_eq!(by_total[2].app, "small");
    }

    #[test]
    fn the_filter_narrows_rows_but_not_the_set() {
        let flows = vec![
            app_flow(located("1.1.1.1", 443), "curl", 1, 1),
            app_flow(located("8.8.8.8", 53), "dig", 1, 1),
        ];
        let mut entries = entries(&flows);
        entries.set_filter("dig".into());
        entries.apply_filter();
        assert_eq!(entries.grid.len(), 1);
        assert_eq!(entries.set.rows.len(), 2);
        assert!(entries.summary().contains("1 of 2 rows match"));
        entries.set_filter("sweden nothing".into());
        entries.apply_filter();
        assert!(entries.grid.is_empty());
    }

    #[test]
    fn selecting_a_marker_picks_its_first_row_and_survives_a_rebuild() {
        let flows = vec![
            app_flow(located("1.1.1.1", 443), "curl", 1, 1),
            app_flow(located("1.1.1.1", 443), "firefox", 1, 1),
            app_flow(located("8.8.8.8", 53), "dig", 1, 1),
        ];
        let mut entries = entries(&flows);
        let _ = entries.select_marker("8.8.8.8:53");
        assert_eq!(entries.selected_marker(), Some("8.8.8.8:53"));
        entries.rebuild(&flows, false, inputs());
        assert_eq!(entries.selected_marker(), Some("8.8.8.8:53"));
        entries.rebuild(&flows[..2], false, inputs());
        assert_eq!(entries.selected_marker(), None);
        assert!(!entries.has_marker("8.8.8.8:53"));
    }

    #[test]
    fn recorded_maps_leave_out_the_speed_columns() {
        let live: Vec<_> = columns::<Message>(false).iter().map(|c| c.id).collect();
        let past: Vec<_> = columns::<Message>(true).iter().map(|c| c.id).collect();
        assert!(live.contains(&"up") && live.contains(&"down"));
        assert!(!past.contains(&"up") && !past.contains(&"down"));
    }
}
