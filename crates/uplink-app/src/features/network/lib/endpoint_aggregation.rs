//! Endpoint capping for the map: beyond a cap, endpoints merge into one point per region so the
//! map stays responsive however many distinct endpoints are active.
//!
//! Generic over a caller-supplied point shape so the map can feed it whatever enrichment it has.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct MapEndpointPoint {
    /// Stable identity, for example `ip:port`.
    pub id: String,
    pub lat: f64,
    pub lon: f64,
    /// ASN, country or region key used to merge points once capped.
    pub region_key: String,
    pub region_label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MapRegionCluster {
    pub region_key: String,
    pub region_label: String,
    /// Mean of the member coordinates.
    pub lat: f64,
    pub lon: f64,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MapEndpointRender {
    Points(Vec<MapEndpointPoint>),
    Clusters(Vec<MapRegionCluster>),
}

pub const MAP_ENDPOINT_CAP: usize = 200;

/// One point per endpoint below `cap`; at or beyond it, one cluster per region in first-seen order.
pub fn cap_endpoints_for_map(endpoints: Vec<MapEndpointPoint>, cap: usize) -> MapEndpointRender {
    if endpoints.len() < cap {
        return MapEndpointRender::Points(endpoints);
    }

    struct Sum {
        label: String,
        lat: f64,
        lon: f64,
        count: usize,
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_region: HashMap<String, Sum> = HashMap::new();
    for point in endpoints {
        match by_region.get_mut(&point.region_key) {
            Some(sum) => {
                sum.lat += point.lat;
                sum.lon += point.lon;
                sum.count += 1;
            }
            None => {
                order.push(point.region_key.clone());
                by_region.insert(
                    point.region_key,
                    Sum {
                        label: point.region_label,
                        lat: point.lat,
                        lon: point.lon,
                        count: 1,
                    },
                );
            }
        }
    }

    MapEndpointRender::Clusters(
        order
            .into_iter()
            .filter_map(|key| {
                let sum = by_region.remove(&key)?;
                Some(MapRegionCluster {
                    region_key: key,
                    region_label: sum.label,
                    lat: sum.lat / sum.count as f64,
                    lon: sum.lon / sum.count as f64,
                    count: sum.count,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic(count: usize, regions: usize) -> Vec<MapEndpointPoint> {
        (0..count)
            .map(|i| {
                let region = i % regions;
                MapEndpointPoint {
                    id: format!("endpoint-{i}"),
                    lat: (region * 10) as f64,
                    lon: (region * 10) as f64,
                    region_key: format!("region-{region}"),
                    region_label: format!("Region {region}"),
                }
            })
            .collect()
    }

    #[test]
    fn renders_one_point_per_endpoint_below_the_cap() {
        let endpoints = synthetic(150, 5);
        assert_eq!(
            cap_endpoints_for_map(endpoints.clone(), MAP_ENDPOINT_CAP),
            MapEndpointRender::Points(endpoints)
        );
    }

    #[test]
    fn aggregates_into_region_clusters_at_the_cap() {
        let MapEndpointRender::Clusters(clusters) =
            cap_endpoints_for_map(synthetic(500, 5), MAP_ENDPOINT_CAP)
        else {
            panic!("expected clusters");
        };
        assert_eq!(clusters.len(), 5);
        assert_eq!(clusters.iter().map(|c| c.count).sum::<usize>(), 500);
    }

    #[test]
    fn averages_a_clusters_coordinates() {
        let point = |id: &str, v: f64| MapEndpointPoint {
            id: id.into(),
            lat: v,
            lon: v,
            region_key: "r".into(),
            region_label: "R".into(),
        };
        assert_eq!(
            cap_endpoints_for_map(vec![point("a", 0.0), point("b", 10.0)], 1),
            MapEndpointRender::Clusters(vec![MapRegionCluster {
                region_key: "r".into(),
                region_label: "R".into(),
                lat: 5.0,
                lon: 5.0,
                count: 2,
            }])
        );
    }

    #[test]
    fn uses_the_documented_default_cap() {
        assert!(matches!(
            cap_endpoints_for_map(synthetic(MAP_ENDPOINT_CAP - 1, 3), MAP_ENDPOINT_CAP),
            MapEndpointRender::Points(_)
        ));
        assert!(matches!(
            cap_endpoints_for_map(synthetic(MAP_ENDPOINT_CAP, 3), MAP_ENDPOINT_CAP),
            MapEndpointRender::Clusters(_)
        ));
    }
}
