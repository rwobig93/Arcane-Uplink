//! Geolocated map points for the live flows, and the region each one clusters into.

use std::collections::HashSet;

use uplink_proto::network::{FlowStat, RemoteEndpoint};

use crate::features::network::lib::endpoint_aggregation::MapEndpointPoint;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointRegion {
    pub key: String,
    pub label: String,
}

/// Region a map point clusters into once the endpoint cap is reached. ASN is preferred over
/// country because it is the finer grouping; an endpoint with neither groups under a single
/// explicit "unknown" bucket rather than being dropped.
pub fn endpoint_region(remote: &RemoteEndpoint) -> EndpointRegion {
    let country = remote
        .geo
        .as_ref()
        .and_then(|geo| geo.country_code.as_deref())
        .filter(|code| !code.is_empty());
    if let Some(asn) = &remote.asn {
        let name = match asn.org.as_deref().filter(|org| !org.is_empty()) {
            Some(org) => format!("AS{} - {org}", asn.number),
            None => format!("AS{}", asn.number),
        };
        return EndpointRegion {
            key: format!("asn:{}", asn.number),
            label: match country {
                Some(country) => format!("{name} ({country})"),
                None => name,
            },
        };
    }
    if let Some(country) = country {
        return EndpointRegion {
            key: format!("country:{country}"),
            label: country.to_owned(),
        };
    }
    EndpointRegion {
        key: "unknown".to_owned(),
        label: "Unknown region".to_owned(),
    }
}

/// `ip:port` identity of a flow's remote endpoint, shared by points, markers and arcs.
pub fn endpoint_id(remote: &RemoteEndpoint) -> String {
    format!("{}:{}", remote.ip, remote.port)
}

/// One map point per distinct `ip:port`, in first-seen order.
///
/// An endpoint is plotted only when enrichment supplied both coordinates. Private and bogon
/// addresses are never looked up and degraded mode has no enrichment at all, so those simply
/// do not appear - they are never placed at `0,0`, which is a real position off West Africa and
/// would draw a false arc there.
pub fn map_endpoints_from_flows(flows: &[FlowStat]) -> Vec<MapEndpointPoint> {
    let mut seen = HashSet::new();
    let mut points = Vec::new();
    for flow in flows {
        let Some((lat, lon)) = plotted_coordinates(&flow.remote) else {
            continue;
        };
        let id = endpoint_id(&flow.remote);
        if !seen.insert(id.clone()) {
            continue;
        }
        let region = endpoint_region(&flow.remote);
        points.push(MapEndpointPoint {
            id,
            lat,
            lon,
            region_key: region.key,
            region_label: region.label,
        });
    }
    points
}

/// Both coordinates, when known and finite.
pub fn plotted_coordinates(remote: &RemoteEndpoint) -> Option<(f64, f64)> {
    remote
        .geo
        .as_ref()
        .and_then(|geo| geo.coordinates())
        .filter(|(lat, lon)| lat.is_finite() && lon.is_finite())
}

#[cfg(test)]
pub(super) mod tests {
    use std::net::IpAddr;

    use uplink_proto::network::{
        AppRef, Direction, EndpointAsn, EndpointGeo, HostSource, Transport,
    };

    use super::*;

    pub fn remote() -> RemoteEndpoint {
        RemoteEndpoint::new(
            "93.184.216.34".parse().expect("ip"),
            443,
            None,
            HostSource::None,
        )
    }

    pub fn geo(lat: Option<f64>, lon: Option<f64>, country: Option<&str>) -> Option<EndpointGeo> {
        Some(EndpointGeo {
            lat,
            lon,
            country_code: country.map(str::to_owned),
            city: None,
        })
    }

    pub fn flow(remote: RemoteEndpoint) -> FlowStat {
        FlowStat {
            app: AppRef {
                app_identity_id: "app-1".into(),
                display_name: "curl".into(),
                exe_path: None,
                pid: None,
                services: Vec::new(),
                systemd_unit: None,
                system_process: false,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote,
            bytes_sent: None,
            bytes_recv: None,
            tx_bps: None,
            rx_bps: None,
            connection_count: 1,
            first_seen_unix_ms: 0,
            last_seen_unix_ms: 1,
            idle_secs: None,
        }
    }

    #[test]
    fn plots_an_endpoint_whose_enrichment_supplied_both_coordinates() {
        let endpoint = RemoteEndpoint {
            geo: Some(EndpointGeo {
                lat: Some(59.3247),
                lon: Some(18.056),
                country_code: Some("SE".into()),
                city: Some("Stockholm".into()),
            }),
            asn: Some(EndpointAsn {
                number: 29518,
                org: Some("Bredband2".into()),
            }),
            ..remote()
        };
        assert_eq!(
            map_endpoints_from_flows(&[flow(endpoint)]),
            vec![MapEndpointPoint {
                id: "93.184.216.34:443".into(),
                lat: 59.3247,
                lon: 18.056,
                region_key: "asn:29518".into(),
                region_label: "AS29518 - Bredband2 (SE)".into(),
            }]
        );
    }

    #[test]
    fn omits_endpoints_with_no_geo_at_all() {
        let private = RemoteEndpoint {
            ip: "10.0.0.1".parse::<IpAddr>().expect("ip"),
            ..remote()
        };
        assert_eq!(map_endpoints_from_flows(&[flow(private)]), Vec::new());
    }

    #[test]
    fn omits_an_endpoint_missing_a_coordinate_instead_of_plotting_it_at_zero() {
        let points = map_endpoints_from_flows(&[
            flow(RemoteEndpoint {
                geo: geo(Some(51.5), None, Some("GB")),
                ..remote()
            }),
            flow(RemoteEndpoint {
                ip: "1.1.1.1".parse().expect("ip"),
                geo: geo(None, Some(18.0), None),
                ..remote()
            }),
        ]);
        assert_eq!(points, Vec::new());
    }

    #[test]
    fn omits_non_finite_coordinates() {
        let points = map_endpoints_from_flows(&[flow(RemoteEndpoint {
            geo: geo(Some(f64::NAN), Some(1.0), None),
            ..remote()
        })]);
        assert_eq!(points, Vec::new());
    }

    #[test]
    fn plots_one_point_per_distinct_ip_and_port() {
        let located = || RemoteEndpoint {
            geo: geo(Some(1.0), Some(2.0), Some("US")),
            ..remote()
        };
        let points = map_endpoints_from_flows(&[
            flow(located()),
            flow(located()),
            flow(RemoteEndpoint {
                port: 80,
                ..located()
            }),
        ]);
        let ids: Vec<_> = points.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["93.184.216.34:443", "93.184.216.34:80"]);
    }

    #[test]
    fn region_prefers_asn_then_country_then_an_explicit_unknown_bucket() {
        let by_asn = RemoteEndpoint {
            asn: Some(EndpointAsn {
                number: 15169,
                org: None,
            }),
            ..remote()
        };
        assert_eq!(endpoint_region(&by_asn).key, "asn:15169");
        let by_country = RemoteEndpoint {
            geo: geo(None, None, Some("DE")),
            ..remote()
        };
        assert_eq!(
            endpoint_region(&by_country),
            EndpointRegion {
                key: "country:DE".into(),
                label: "DE".into()
            }
        );
        assert_eq!(
            endpoint_region(&remote()),
            EndpointRegion {
                key: "unknown".into(),
                label: "Unknown region".into()
            }
        );
    }
}
