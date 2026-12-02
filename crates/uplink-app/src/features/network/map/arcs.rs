//! Arcs from the home location to each plotted point or cluster, drawn as great circles.

use crate::config::HomeLocation;
use crate::features::network::lib::endpoint_aggregation::MapEndpointRender;

use super::projection::GeoPoint;

#[derive(Debug, Clone, PartialEq)]
pub struct ArcDatum {
    /// Matches the id of the marker the arc ends at.
    pub id: String,
    pub source_lat: f64,
    pub source_lon: f64,
    pub target_lat: f64,
    pub target_lon: f64,
    pub label: String,
    pub count: usize,
}

impl ArcDatum {
    pub fn source(&self) -> GeoPoint {
        GeoPoint::new(self.source_lon, self.source_lat)
    }

    pub fn target(&self) -> GeoPoint {
        GeoPoint::new(self.target_lon, self.target_lat)
    }
}

/// One arc per rendered point or cluster, starting at `home`. Without a home location the map
/// draws endpoints without arcs, so this returns nothing whenever `home` is `None`.
pub fn compute_arc_data(home: Option<HomeLocation>, render: &MapEndpointRender) -> Vec<ArcDatum> {
    let Some(home) = home else {
        return Vec::new();
    };
    match render {
        MapEndpointRender::Points(points) => points
            .iter()
            .map(|point| ArcDatum {
                id: point.id.clone(),
                source_lat: home.lat,
                source_lon: home.lon,
                target_lat: point.lat,
                target_lon: point.lon,
                label: point.region_label.clone(),
                count: 1,
            })
            .collect(),
        MapEndpointRender::Clusters(clusters) => clusters
            .iter()
            .map(|cluster| ArcDatum {
                id: cluster.region_key.clone(),
                source_lat: home.lat,
                source_lon: home.lon,
                target_lat: cluster.lat,
                target_lon: cluster.lon,
                label: cluster.region_label.clone(),
                count: cluster.count,
            })
            .collect(),
    }
}

/// Angular step between great-circle samples, in degrees.
const STEP_DEGREES: f64 = 1.5;
const MAX_SEGMENTS: usize = 128;

/// Points along the great circle from `from` toward `to`, ending `fraction` (0..=1) of the way
/// there, so a growing arc follows the same path as the finished one.
///
/// Identical points give a single point. Antipodal points have no unique great circle, so they
/// fall back to a straight line in longitude/latitude.
pub fn great_circle(from: GeoPoint, to: GeoPoint, fraction: f64) -> Vec<GeoPoint> {
    let fraction = fraction.clamp(0.0, 1.0);
    let a = unit_vector(from);
    let b = unit_vector(to);
    let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).clamp(-1.0, 1.0);
    let omega = dot.acos();
    if omega < 1e-9 {
        return vec![from];
    }
    let segments =
        ((omega.to_degrees() * fraction / STEP_DEGREES).ceil() as usize).clamp(1, MAX_SEGMENTS);
    let sin_omega = omega.sin();
    let antipodal = sin_omega < 1e-9;
    (0..=segments)
        .map(|i| {
            if i == 0 {
                return from;
            }
            if i == segments && fraction == 1.0 {
                return to;
            }
            let t = fraction * i as f64 / segments as f64;
            if antipodal {
                return GeoPoint::new(
                    from.lon + (to.lon - from.lon) * t,
                    from.lat + (to.lat - from.lat) * t,
                );
            }
            let wa = ((1.0 - t) * omega).sin() / sin_omega;
            let wb = (t * omega).sin() / sin_omega;
            from_unit_vector([
                wa * a[0] + wb * b[0],
                wa * a[1] + wb * b[1],
                wa * a[2] + wb * b[2],
            ])
        })
        .collect()
}

/// Splits a polyline wherever it crosses the antimeridian, ending one run at the map edge and
/// starting the next on the opposite edge, so no segment is drawn across the whole map.
pub fn split_at_antimeridian(points: &[GeoPoint]) -> Vec<Vec<GeoPoint>> {
    let mut runs = Vec::new();
    let mut run: Vec<GeoPoint> = Vec::new();
    for &point in points {
        if let Some(&last) = run.last() {
            let delta = point.lon - last.lon;
            if delta.abs() > 180.0 {
                let edge = if last.lon > 0.0 { 180.0 } else { -180.0 };
                let continued = point.lon - 360.0 * delta.signum();
                let t = (edge - last.lon) / (continued - last.lon);
                let lat = last.lat + (point.lat - last.lat) * t;
                run.push(GeoPoint::new(edge, lat));
                runs.push(std::mem::take(&mut run));
                run.push(GeoPoint::new(-edge, lat));
            }
        }
        run.push(point);
    }
    if !run.is_empty() {
        runs.push(run);
    }
    runs
}

fn unit_vector(point: GeoPoint) -> [f64; 3] {
    let (lat, lon) = (point.lat.to_radians(), point.lon.to_radians());
    [lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()]
}

fn from_unit_vector(v: [f64; 3]) -> GeoPoint {
    let lat = v[2].clamp(-1.0, 1.0).asin().to_degrees();
    let lon = v[1].atan2(v[0]).to_degrees();
    GeoPoint::new(lon, lat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::network::lib::endpoint_aggregation::{MapEndpointPoint, MapRegionCluster};

    fn points() -> MapEndpointRender {
        MapEndpointRender::Points(vec![MapEndpointPoint {
            id: "e1".into(),
            lat: 10.0,
            lon: 20.0,
            region_key: "r1".into(),
            region_label: "R1".into(),
        }])
    }

    const HOME: HomeLocation = HomeLocation { lat: 1.0, lon: 2.0 };

    #[test]
    fn draws_no_arcs_when_no_home_location_is_set() {
        assert_eq!(compute_arc_data(None, &points()), Vec::new());
    }

    #[test]
    fn draws_one_arc_per_point_from_the_home_location() {
        assert_eq!(
            compute_arc_data(Some(HOME), &points()),
            vec![ArcDatum {
                id: "e1".into(),
                source_lat: 1.0,
                source_lon: 2.0,
                target_lat: 10.0,
                target_lon: 20.0,
                label: "R1".into(),
                count: 1,
            }]
        );
    }

    #[test]
    fn draws_one_arc_per_cluster_carrying_the_member_count() {
        let clusters = MapEndpointRender::Clusters(vec![MapRegionCluster {
            region_key: "r1".into(),
            region_label: "R1".into(),
            lat: 5.0,
            lon: 6.0,
            count: 42,
        }]);
        assert_eq!(
            compute_arc_data(Some(HOME), &clusters),
            vec![ArcDatum {
                id: "r1".into(),
                source_lat: 1.0,
                source_lon: 2.0,
                target_lat: 5.0,
                target_lon: 6.0,
                label: "R1".into(),
                count: 42,
            }]
        );
    }

    #[test]
    fn draws_no_arcs_for_an_empty_render_regardless_of_home_location() {
        assert_eq!(
            compute_arc_data(Some(HOME), &MapEndpointRender::Points(Vec::new())),
            Vec::new()
        );
    }

    fn close(a: GeoPoint, b: GeoPoint) -> bool {
        (a.lon - b.lon).abs() < 1e-6 && (a.lat - b.lat).abs() < 1e-6
    }

    #[test]
    fn great_circle_starts_and_ends_at_its_endpoints() {
        let from = GeoPoint::new(-74.006, 40.7128);
        let to = GeoPoint::new(-0.1276, 51.5072);
        let path = great_circle(from, to, 1.0);
        assert!(close(path[0], from));
        assert!(close(*path.last().expect("points"), to));
        assert!(path.len() > 10);
    }

    #[test]
    fn great_circle_bows_toward_the_pole() {
        let path = great_circle(
            GeoPoint::new(-74.006, 40.7128),
            GeoPoint::new(-0.1276, 51.5072),
            1.0,
        );
        let highest = path.iter().map(|p| p.lat).fold(f64::MIN, f64::max);
        assert!(highest > 51.6, "{highest}");
    }

    #[test]
    fn great_circle_along_the_equator_stays_on_it() {
        for point in great_circle(GeoPoint::new(0.0, 0.0), GeoPoint::new(90.0, 0.0), 1.0) {
            assert!(point.lat.abs() < 1e-9);
        }
    }

    #[test]
    fn a_partial_great_circle_follows_the_full_path() {
        let from = GeoPoint::new(10.0, 50.0);
        let to = GeoPoint::new(140.0, 35.0);
        let full = great_circle(from, to, 1.0);
        let half = great_circle(from, to, 0.5);
        let end = *half.last().expect("points");
        let nearest = full
            .iter()
            .map(|p| (p.lon - end.lon).hypot(p.lat - end.lat))
            .fold(f64::MAX, f64::min);
        assert!(nearest < STEP_DEGREES * 1.5, "{nearest}");
        assert!(great_circle(from, to, 0.0).iter().all(|p| close(*p, from)));
    }

    #[test]
    fn degenerate_great_circles() {
        let here = GeoPoint::new(12.0, 34.0);
        assert_eq!(great_circle(here, here, 1.0), vec![here]);
        let path = great_circle(GeoPoint::new(0.0, 0.0), GeoPoint::new(180.0, 0.0), 1.0);
        assert!(close(
            *path.last().expect("points"),
            GeoPoint::new(180.0, 0.0)
        ));
        assert!(path.iter().all(|p| p.lon.is_finite() && p.lat.is_finite()));
    }

    #[test]
    fn splits_a_path_crossing_the_antimeridian() {
        let path = great_circle(
            GeoPoint::new(-118.2437, 34.0522),
            GeoPoint::new(139.6917, 35.6895),
            1.0,
        );
        let runs = split_at_antimeridian(&path);
        assert_eq!(runs.len(), 2);
        let end = *runs[0].last().expect("first run");
        let start = runs[1][0];
        assert_eq!(end.lon, -180.0);
        assert_eq!(start.lon, 180.0);
        assert!((end.lat - start.lat).abs() < 1e-12);
        for run in &runs {
            for pair in run.windows(2) {
                assert!((pair[1].lon - pair[0].lon).abs() <= 180.0);
            }
        }
        assert_eq!(
            runs.iter().map(Vec::len).sum::<usize>(),
            path.len() + 2,
            "one extra edge point per side"
        );
    }

    #[test]
    fn leaves_a_path_that_does_not_cross_alone() {
        let path = great_circle(GeoPoint::new(-74.0, 40.7), GeoPoint::new(2.35, 48.85), 1.0);
        assert_eq!(split_at_antimeridian(&path), vec![path.clone()]);
        assert!(split_at_antimeridian(&[]).is_empty());
    }

    #[test]
    fn crossing_latitude_is_interpolated_across_the_seam() {
        let runs = split_at_antimeridian(&[GeoPoint::new(170.0, 0.0), GeoPoint::new(-170.0, 20.0)]);
        assert_eq!(
            runs,
            vec![
                vec![GeoPoint::new(170.0, 0.0), GeoPoint::new(180.0, 10.0)],
                vec![GeoPoint::new(-180.0, 10.0), GeoPoint::new(-170.0, 20.0)],
            ]
        );
    }
}
