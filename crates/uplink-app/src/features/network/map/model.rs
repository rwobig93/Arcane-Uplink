//! What the map draws for one set of live flows: markers sized by traffic, arcs from home and
//! the hover text for each marker.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use uplink_proto::network::FlowStat;

use super::arcs::{compute_arc_data, ArcDatum};
use super::endpoints::{endpoint_id, map_endpoints_from_flows, plotted_coordinates};
use super::projection::GeoPoint;
use crate::config::HomeLocation;
use crate::features::network::lib::endpoint_aggregation::{
    cap_endpoints_for_map, MapEndpointRender, MAP_ENDPOINT_CAP,
};
use crate::format::units::format_size;

pub const MIN_MARKER_RADIUS: f32 = 3.0;
pub const MAX_MARKER_RADIUS: f32 = 12.0;
/// App names listed in a tooltip before the rest collapse into "+N more".
const TOOLTIP_APPS: usize = 3;

/// A plotted endpoint, or a region cluster once the endpoint cap is reached.
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    /// `ip:port` for an endpoint, the region key for a cluster; arcs share it.
    pub id: String,
    pub position: GeoPoint,
    pub region_label: String,
    /// Endpoints merged into this marker (1 unless clustered).
    pub endpoints: usize,
    pub clustered: bool,
    /// Indices into the flows the model was built from.
    pub flows: Vec<usize>,
    /// Bytes both ways; `None` when no member flow reports byte counts.
    pub bytes: Option<u64>,
    pub connections: u64,
}

impl Marker {
    /// Dot radius: logarithmic in traffic, so a busy endpoint stands out without swallowing
    /// its neighbours. Connection count stands in when byte counts are unavailable.
    pub fn radius(&self) -> f32 {
        let radius = match self.bytes {
            Some(bytes) => 3.0 + 0.45 * (1.0 + bytes as f64 / 1024.0).log2(),
            None => 3.0 + 1.5 * (1.0 + self.connections as f64).log2(),
        };
        (radius as f32).clamp(MIN_MARKER_RADIUS, MAX_MARKER_RADIUS)
    }

    /// Hover text: a title line, then detail lines.
    pub fn tooltip(&self, flows: &[FlowStat]) -> Vec<String> {
        let members: Vec<&FlowStat> = self.flows.iter().filter_map(|&i| flows.get(i)).collect();
        let mut lines = Vec::new();
        if self.clustered {
            lines.push(self.region_label.clone());
            lines.push(format!(
                "{} remote server{}",
                self.endpoints,
                if self.endpoints == 1 { "" } else { "s" }
            ));
        } else if let Some(flow) = members.first() {
            let remote = &flow.remote;
            let address = endpoint_id(remote);
            match remote.host.as_deref().filter(|host| !host.is_empty()) {
                Some(host) => {
                    lines.push(host.to_owned());
                    lines.push(address);
                }
                None => lines.push(address),
            }
        }
        lines.push(apps_line(&members));
        lines.push(format!("Data: {}", format_size(self.bytes)));
        if !self.clustered {
            if let Some(place) = members.first().and_then(|flow| place(flow)) {
                lines.push(place);
            }
            lines.push(self.region_label.clone());
        }
        lines
    }
}

fn apps_line(members: &[&FlowStat]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for flow in members {
        let name = flow.app.display_name.as_str();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let label = if names.len() == 1 { "App" } else { "Apps" };
    let shown = names
        .iter()
        .take(TOOLTIP_APPS)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(TOOLTIP_APPS) {
        0 => format!("{label}: {shown}"),
        more => format!("{label}: {shown} +{more} more"),
    }
}

fn place(flow: &FlowStat) -> Option<String> {
    let geo = flow.remote.geo.as_ref()?;
    let city = geo.city.as_deref().filter(|c| !c.is_empty());
    let country = geo.country_code.as_deref().filter(|c| !c.is_empty());
    match (city, country) {
        (Some(city), Some(country)) => Some(format!("{city}, {country}")),
        (Some(only), None) | (None, Some(only)) => Some(only.to_owned()),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MapModel {
    pub markers: Vec<Marker>,
    pub arcs: Vec<ArcDatum>,
    pub home: Option<GeoPoint>,
    /// Distinct geolocated endpoints, before clustering.
    pub endpoint_count: usize,
    pub clustered: bool,
    /// Changes whenever anything drawn changes; keys the canvas cache.
    pub revision: u64,
}

impl MapModel {
    pub fn build(flows: &[FlowStat], home: Option<HomeLocation>) -> Self {
        let points = map_endpoints_from_flows(flows);
        let endpoint_count = points.len();
        let mut flows_by_endpoint: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, flow) in flows.iter().enumerate() {
            if plotted_coordinates(&flow.remote).is_some() {
                flows_by_endpoint
                    .entry(endpoint_id(&flow.remote))
                    .or_default()
                    .push(index);
            }
        }
        let mut flows_by_region: HashMap<&str, Vec<usize>> = HashMap::new();
        for point in &points {
            if let Some(indices) = flows_by_endpoint.get(&point.id) {
                flows_by_region
                    .entry(point.region_key.as_str())
                    .or_default()
                    .extend(indices);
            }
        }
        let render = cap_endpoints_for_map(points.clone(), MAP_ENDPOINT_CAP);
        let arcs = compute_arc_data(home, &render);
        let markers: Vec<Marker> = match &render {
            MapEndpointRender::Points(points) => points
                .iter()
                .map(|point| {
                    Marker::new(
                        point.id.clone(),
                        GeoPoint::new(point.lon, point.lat),
                        point.region_label.clone(),
                        1,
                        false,
                        flows_by_endpoint.remove(&point.id).unwrap_or_default(),
                        flows,
                    )
                })
                .collect(),
            MapEndpointRender::Clusters(clusters) => clusters
                .iter()
                .map(|cluster| {
                    let mut members = flows_by_region
                        .remove(cluster.region_key.as_str())
                        .unwrap_or_default();
                    members.sort_unstable();
                    Marker::new(
                        cluster.region_key.clone(),
                        GeoPoint::new(cluster.lon, cluster.lat),
                        cluster.region_label.clone(),
                        cluster.count,
                        true,
                        members,
                        flows,
                    )
                })
                .collect(),
        };
        let home = home.map(|h| GeoPoint::new(h.lon, h.lat));
        let clustered = matches!(render, MapEndpointRender::Clusters(_));
        let revision = revision(&markers, home);
        Self {
            markers,
            arcs,
            home,
            endpoint_count,
            clustered,
            revision,
        }
    }

    pub fn marker(&self, id: &str) -> Option<&Marker> {
        self.markers.iter().find(|marker| marker.id == id)
    }
}

impl Marker {
    fn new(
        id: String,
        position: GeoPoint,
        region_label: String,
        endpoints: usize,
        clustered: bool,
        members: Vec<usize>,
        flows: &[FlowStat],
    ) -> Self {
        let mut bytes = None;
        let mut connections = 0_u64;
        for flow in members.iter().filter_map(|&i| flows.get(i)) {
            connections = connections.saturating_add(flow.connection_count);
            if flow.bytes_sent.is_some() || flow.bytes_recv.is_some() {
                let total = flow
                    .bytes_sent
                    .unwrap_or(0)
                    .saturating_add(flow.bytes_recv.unwrap_or(0));
                bytes = Some(bytes.unwrap_or(0_u64).saturating_add(total));
            }
        }
        Self {
            id,
            position,
            region_label,
            endpoints,
            clustered,
            flows: members,
            bytes,
            connections,
        }
    }
}

fn revision(markers: &[Marker], home: Option<GeoPoint>) -> u64 {
    let mut hasher = DefaultHasher::new();
    home.map(|h| (h.lon.to_bits(), h.lat.to_bits()))
        .hash(&mut hasher);
    for marker in markers {
        marker.id.hash(&mut hasher);
        marker.position.lon.to_bits().hash(&mut hasher);
        marker.position.lat.to_bits().hash(&mut hasher);
        marker.radius().to_bits().hash(&mut hasher);
        marker.endpoints.hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{EndpointAsn, RemoteEndpoint};

    use super::super::endpoints::tests::{flow, geo, remote};
    use super::*;

    fn located(ip: &str, port: u16, lat: f64, lon: f64) -> RemoteEndpoint {
        RemoteEndpoint {
            ip: ip.parse().expect("ip"),
            port,
            geo: geo(Some(lat), Some(lon), Some("SE")),
            ..remote()
        }
    }

    fn with_bytes(mut flow: FlowStat, app: &str, sent: u64, recv: u64) -> FlowStat {
        flow.app.display_name = app.into();
        flow.bytes_sent = Some(sent);
        flow.bytes_recv = Some(recv);
        flow
    }

    #[test]
    fn merges_flows_to_the_same_endpoint_into_one_marker() {
        let flows = vec![
            with_bytes(flow(located("1.1.1.1", 443, 59.0, 18.0)), "curl", 100, 200),
            with_bytes(flow(located("1.1.1.1", 443, 59.0, 18.0)), "firefox", 1, 2),
            flow(remote()),
        ];
        let model = MapModel::build(&flows, None);
        assert_eq!(model.markers.len(), 1);
        assert_eq!(model.endpoint_count, 1);
        let marker = &model.markers[0];
        assert_eq!(marker.flows, vec![0, 1]);
        assert_eq!(marker.bytes, Some(303));
        assert_eq!(marker.connections, 2);
        assert!(model.arcs.is_empty(), "no home, no arcs");
        assert!(!model.clustered);
    }

    #[test]
    fn arcs_start_at_home_and_share_marker_ids() {
        let flows = vec![flow(located("1.1.1.1", 443, 59.0, 18.0))];
        let model = MapModel::build(
            &flows,
            Some(HomeLocation {
                lat: 40.0,
                lon: -74.0,
            }),
        );
        assert_eq!(model.arcs.len(), 1);
        assert_eq!(model.arcs[0].id, model.markers[0].id);
        assert_eq!(model.arcs[0].source(), GeoPoint::new(-74.0, 40.0));
        assert_eq!(model.home, Some(GeoPoint::new(-74.0, 40.0)));
    }

    #[test]
    fn clusters_beyond_the_cap_and_keeps_every_member_flow() {
        let flows: Vec<FlowStat> = (0..MAP_ENDPOINT_CAP + 10)
            .map(|i| {
                let mut endpoint = located("2.2.2.2", i as u16, 10.0, 20.0);
                endpoint.asn = Some(EndpointAsn {
                    number: (i % 2) as u32,
                    org: None,
                });
                with_bytes(flow(endpoint), "app", 1, 0)
            })
            .collect();
        let model = MapModel::build(&flows, Some(HomeLocation { lat: 0.0, lon: 0.0 }));
        assert!(model.clustered);
        assert_eq!(model.markers.len(), 2);
        assert_eq!(model.arcs.len(), 2);
        assert_eq!(
            model.markers.iter().map(|m| m.flows.len()).sum::<usize>(),
            flows.len()
        );
        assert_eq!(
            model.markers.iter().map(|m| m.endpoints).sum::<usize>(),
            flows.len()
        );
        assert_eq!(model.markers[0].bytes, Some(105));
        let tooltip = model.markers[0].tooltip(&flows);
        assert_eq!(tooltip[0], "AS0 (SE)");
        assert_eq!(tooltip[1], "105 remote servers");
    }

    #[test]
    fn marker_radius_grows_with_traffic_within_bounds() {
        let marker = |bytes: Option<u64>, connections: u64| Marker {
            id: "m".into(),
            position: GeoPoint::new(0.0, 0.0),
            region_label: String::new(),
            endpoints: 1,
            clustered: false,
            flows: Vec::new(),
            bytes,
            connections,
        };
        let small = marker(Some(0), 1).radius();
        let medium = marker(Some(1 << 20), 1).radius();
        let large = marker(Some(1 << 40), 1).radius();
        assert_eq!(small, MIN_MARKER_RADIUS);
        assert!(small < medium && medium < large);
        assert_eq!(large, MAX_MARKER_RADIUS);
        assert!(marker(None, 8).radius() > marker(None, 1).radius());
    }

    #[test]
    fn tooltip_names_host_apps_bytes_and_place() {
        let mut endpoint = located("1.1.1.1", 443, 59.0, 18.0);
        endpoint.host = Some("one.one.one.one".into());
        if let Some(geo) = endpoint.geo.as_mut() {
            geo.city = Some("Stockholm".into());
        }
        let flows = vec![
            with_bytes(flow(endpoint.clone()), "curl", 1024, 1024),
            with_bytes(flow(endpoint.clone()), "firefox", 0, 0),
            with_bytes(flow(endpoint.clone()), "git", 0, 0),
            with_bytes(flow(endpoint.clone()), "ssh", 0, 0),
            with_bytes(flow(endpoint), "curl", 0, 0),
        ];
        let model = MapModel::build(&flows, None);
        let lines = model.markers[0].tooltip(&flows);
        assert_eq!(lines[0], "one.one.one.one");
        assert_eq!(lines[1], "1.1.1.1:443");
        assert_eq!(lines[2], "Apps: curl, firefox, git +1 more");
        assert_eq!(lines[3], format!("Data: {}", format_size(Some(2048))));
        assert_eq!(lines[4], "Stockholm, SE");
        assert_eq!(lines[5], "SE");
    }

    #[test]
    fn tooltip_reports_unknown_bytes_and_falls_back_to_the_address() {
        let flows = vec![flow(located("1.1.1.1", 443, 59.0, 18.0))];
        let model = MapModel::build(&flows, None);
        let lines = model.markers[0].tooltip(&flows);
        assert_eq!(lines[0], "1.1.1.1:443");
        assert_eq!(lines[1], "App: curl");
        assert_eq!(lines[2], format!("Data: {}", format_size(None)));
    }

    #[test]
    fn revision_follows_drawn_content_only() {
        let flows = vec![flow(located("1.1.1.1", 443, 59.0, 18.0))];
        let a = MapModel::build(&flows, None);
        let mut later = flows.clone();
        later[0].last_seen_unix_ms = 99;
        assert_eq!(a.revision, MapModel::build(&later, None).revision);
        let homed = MapModel::build(&flows, Some(HomeLocation { lat: 1.0, lon: 2.0 }));
        assert_ne!(a.revision, homed.revision);
        let moved = MapModel::build(&[flow(located("1.1.1.1", 443, 50.0, 18.0))], None);
        assert_ne!(a.revision, moved.revision);
    }
}
