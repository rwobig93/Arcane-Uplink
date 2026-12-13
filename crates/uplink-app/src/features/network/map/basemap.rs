//! Offline country outlines: Natural Earth 1:110m, embedded and parsed once on first use.
//!
//! The converted GeoJSON keeps rings that wrap across the antimeridian (Russia, Fiji) and the
//! Antarctic ring that circles the pole. Drawn as-is on a flat map those would streak across
//! the whole world, so loading splits wrapping rings at +-180 and closes polar rings along the
//! pole edge.

use std::sync::LazyLock;

use geojson::{FeatureCollection, GeometryValue, Position};
use iced::widget::canvas::Path;
use iced::Size;

use super::projection::{GeoBounds, GeoPoint, Viewport};

static SOURCE: &[u8] = include_bytes!("../../../../assets/map/countries-110m.geojson");

/// Closed ring of `[lon, lat]` vertices; the closing vertex repeats the first.
pub type Ring = Vec<[f32; 2]>;

#[derive(Debug, Clone, PartialEq)]
pub struct Country {
    pub name: String,
    pub bounds: GeoBounds,
    /// Every ring of every polygon; holes included, so fill with the even-odd rule.
    pub rings: Vec<Ring>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Basemap {
    countries: Vec<Country>,
}

impl Basemap {
    /// The bundled world, parsed on first use. A broken asset logs and yields an empty map
    /// rather than taking the screen down; a test keeps the asset valid.
    pub fn world() -> &'static Basemap {
        static WORLD: LazyLock<Basemap> = LazyLock::new(|| {
            Basemap::parse(SOURCE).unwrap_or_else(|error| {
                tracing::warn!(%error, "bundled world map could not be parsed");
                Basemap::default()
            })
        });
        &WORLD
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let collection: FeatureCollection = serde_json::from_slice(bytes)?;
        let countries = collection
            .features
            .into_iter()
            .filter_map(|feature| {
                let name = feature
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("name"))
                    .and_then(|name| name.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let polygons = match feature.geometry?.value {
                    GeometryValue::Polygon { coordinates } => vec![coordinates],
                    GeometryValue::MultiPolygon { coordinates } => coordinates,
                    _ => return None,
                };
                Country::new(name, &polygons)
            })
            .collect();
        Ok(Self { countries })
    }

    #[cfg(test)]
    pub fn countries(&self) -> &[Country] {
        &self.countries
    }

    /// One path of every country ring that intersects `cull`, projected with its longitudes
    /// moved by `shift_lon` degrees; vertices closer than `min_step` pixels are merged.
    pub fn outline_path(
        &self,
        viewport: &Viewport,
        size: Size,
        cull: &GeoBounds,
        shift_lon: f64,
        min_step: f64,
    ) -> Path {
        Path::new(|builder| {
            for country in self.countries.iter().filter(|c| c.bounds.intersects(cull)) {
                for ring in &country.rings {
                    let mut points = ring.iter().map(|p| {
                        viewport.project(
                            GeoPoint::new(f64::from(p[0]) + shift_lon, f64::from(p[1])),
                            size,
                        )
                    });
                    let Some(first) = points.next() else {
                        continue;
                    };
                    builder.move_to(first.to_point());
                    let mut last = first;
                    for point in points {
                        if (point.x - last.x).abs() + (point.y - last.y).abs() >= min_step {
                            builder.line_to(point.to_point());
                            last = point;
                        }
                    }
                    builder.close();
                }
            }
        })
    }
}

impl Country {
    fn new(name: String, polygons: &[Vec<Vec<Position>>]) -> Option<Self> {
        let rings: Vec<Ring> = polygons
            .iter()
            .flatten()
            .filter_map(|ring| {
                let points: Vec<GeoPoint> = ring
                    .iter()
                    .filter(|p| p.len() >= 2)
                    .map(|p| GeoPoint::new(p[0], p[1]))
                    .collect();
                (points.len() >= 3).then_some(points)
            })
            .flat_map(|ring| normalize_ring(&ring))
            .map(|ring| ring.iter().map(|p| [p.lon as f32, p.lat as f32]).collect())
            .collect();
        let bounds = GeoBounds::around(
            rings
                .iter()
                .flatten()
                .map(|p| GeoPoint::new(f64::from(p[0]), f64::from(p[1]))),
        )?;
        Some(Self {
            name,
            bounds,
            rings,
        })
    }
}

/// Rewrites one ring so every vertex lies within +-180 longitude and no edge spans the map.
///
/// The ring is first made continuous by unwrapping longitude jumps. A ring whose unwrapped end
/// lands a full turn from its start circles a pole; it is closed along that pole instead. Any
/// other ring reaching past +-180 is cut at the antimeridian and the overhang shifted back onto
/// the other side of the map.
pub fn normalize_ring(ring: &[GeoPoint]) -> Vec<Vec<GeoPoint>> {
    let Some(&first) = ring.first() else {
        return Vec::new();
    };
    let mut unwrapped = Vec::with_capacity(ring.len());
    let mut previous = first.lon;
    for point in ring {
        let mut lon = point.lon;
        while lon - previous > 180.0 {
            lon -= 360.0;
        }
        while lon - previous < -180.0 {
            lon += 360.0;
        }
        unwrapped.push(GeoPoint::new(lon, point.lat));
        previous = lon;
    }
    let drift = unwrapped[unwrapped.len() - 1].lon - first.lon;
    if drift.abs() > 180.0 {
        return vec![close_polar_ring(ring)];
    }

    let (west, east) = unwrapped.iter().fold((f64::MAX, f64::MIN), |(w, e), p| {
        (w.min(p.lon), e.max(p.lon))
    });
    if west >= -180.0 && east <= 180.0 {
        return vec![unwrapped];
    }
    let mut pieces = vec![clip_longitude(&unwrapped, -180.0, 180.0)];
    if east > 180.0 {
        pieces.push(shift(&clip_longitude(&unwrapped, 180.0, 540.0), -360.0));
    }
    if west < -180.0 {
        pieces.push(shift(&clip_longitude(&unwrapped, -540.0, -180.0), 360.0));
    }
    pieces.retain(|piece| piece.len() >= 3);
    pieces
}

/// Replaces the seam edge of a pole-circling ring with a detour along the pole.
fn close_polar_ring(ring: &[GeoPoint]) -> Vec<GeoPoint> {
    let mean_lat = ring.iter().map(|p| p.lat).sum::<f64>() / ring.len() as f64;
    let pole = if mean_lat < 0.0 { -90.0 } else { 90.0 };
    let mut out = Vec::with_capacity(ring.len() + 2);
    for pair in ring.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        out.push(a);
        if (b.lon - a.lon).abs() > 180.0 {
            let edge = 180.0_f64.copysign(a.lon);
            out.push(GeoPoint::new(edge, pole));
            out.push(GeoPoint::new(-edge, pole));
        }
    }
    out.extend(ring.last().copied());
    out
}

/// Sutherland-Hodgman clip of a closed ring to the band `west..=east`.
fn clip_longitude(ring: &[GeoPoint], west: f64, east: f64) -> Vec<GeoPoint> {
    let keep_east_of = |points: &[GeoPoint]| clip_half(points, |p| p.lon >= west, west);
    let keep_west_of = |points: &[GeoPoint]| clip_half(points, |p| p.lon <= east, east);
    let mut clipped = keep_west_of(&keep_east_of(ring));
    if let (Some(&first), Some(&last)) = (clipped.first(), clipped.last()) {
        if first != last {
            clipped.push(first);
        }
    }
    clipped
}

fn clip_half(ring: &[GeoPoint], inside: impl Fn(&GeoPoint) -> bool, edge: f64) -> Vec<GeoPoint> {
    let crossing = |a: GeoPoint, b: GeoPoint| {
        let t = (edge - a.lon) / (b.lon - a.lon);
        GeoPoint::new(edge, a.lat + (b.lat - a.lat) * t)
    };
    let mut out = Vec::with_capacity(ring.len());
    for (i, &current) in ring.iter().enumerate() {
        let previous = ring[(i + ring.len() - 1) % ring.len()];
        match (inside(&previous), inside(&current)) {
            (true, true) => out.push(current),
            (true, false) => out.push(crossing(previous, current)),
            (false, true) => {
                out.push(crossing(previous, current));
                out.push(current);
            }
            (false, false) => {}
        }
    }
    out
}

fn shift(ring: &[GeoPoint], by: f64) -> Vec<GeoPoint> {
    ring.iter()
        .map(|p| GeoPoint::new(p.lon + by, p.lat))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(points: &[(f64, f64)]) -> Vec<GeoPoint> {
        points
            .iter()
            .map(|&(lon, lat)| GeoPoint::new(lon, lat))
            .collect()
    }

    /// The polar closure runs along the pole from one map edge to the other: the bottom or top
    /// border of the map, the one edge allowed to span it.
    fn along_pole(pair: &[[f32; 2]]) -> bool {
        pair[0][1] == pair[1][1] && pair[0][1].abs() == 90.0
    }

    fn assert_within_world(rings: &[Vec<GeoPoint>]) {
        for ring in rings {
            for point in ring {
                assert!((-180.0..=180.0).contains(&point.lon), "{point:?}");
            }
            for pair in ring.windows(2) {
                let along_pole = pair[0].lat == pair[1].lat && pair[0].lat.abs() == 90.0;
                assert!(
                    along_pole || (pair[1].lon - pair[0].lon).abs() <= 180.0,
                    "{pair:?}"
                );
            }
        }
    }

    #[test]
    fn leaves_ordinary_rings_untouched() {
        let square = ring(&[
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 10.0),
            (0.0, 0.0),
        ]);
        assert_eq!(normalize_ring(&square), vec![square]);
    }

    #[test]
    fn splits_a_ring_wrapping_across_the_antimeridian() {
        let wrapping = ring(&[
            (170.0, 60.0),
            (-170.0, 60.0),
            (-170.0, 70.0),
            (170.0, 70.0),
            (170.0, 60.0),
        ]);
        let pieces = normalize_ring(&wrapping);
        assert_eq!(pieces.len(), 2);
        assert_within_world(&pieces);
        let east = &pieces[0];
        let west = &pieces[1];
        assert!(east.iter().all(|p| p.lon >= 170.0));
        assert!(west.iter().all(|p| p.lon <= -170.0));
        assert!(east.iter().any(|p| p.lon == 180.0));
        assert!(west.iter().any(|p| p.lon == -180.0));
    }

    #[test]
    fn closes_a_pole_circling_ring_along_the_pole() {
        let antarctic = ring(&[
            (-180.0, -80.0),
            (-60.0, -70.0),
            (60.0, -70.0),
            (180.0, -80.0),
            (-180.0, -80.0),
        ]);
        let pieces = normalize_ring(&antarctic);
        assert_eq!(pieces.len(), 1);
        assert_within_world(&pieces);
        assert!(pieces[0].contains(&GeoPoint::new(180.0, -90.0)));
        assert!(pieces[0].contains(&GeoPoint::new(-180.0, -90.0)));
    }

    #[test]
    fn bundled_world_parses_with_every_ring_on_the_map() {
        let world = Basemap::parse(SOURCE).expect("bundled map parses");
        assert!(world.countries().len() > 150);
        for name in ["Russia", "Fiji", "Antarctica", "Sweden", "Brazil"] {
            assert!(
                world.countries().iter().any(|c| c.name == name),
                "{name} missing"
            );
        }
        for country in world.countries() {
            assert!(!country.rings.is_empty(), "{}", country.name);
            for ring in &country.rings {
                assert!(ring.len() >= 3, "{}", country.name);
                for point in ring {
                    assert!((-180.0..=180.0).contains(&point[0]), "{}", country.name);
                    assert!((-90.0..=90.0).contains(&point[1]), "{}", country.name);
                }
                for pair in ring.windows(2) {
                    assert!(
                        along_pole(pair) || (pair[1][0] - pair[0][0]).abs() <= 180.0,
                        "{} streaks across the map",
                        country.name
                    );
                }
            }
        }
        let russia = world
            .countries()
            .iter()
            .find(|c| c.name == "Russia")
            .expect("Russia");
        assert!(russia.bounds.west <= -179.0 && russia.bounds.east >= 179.0);
    }

    #[test]
    fn world_is_shared_and_matches_the_asset() {
        assert!(std::ptr::eq(Basemap::world(), Basemap::world()));
        assert_eq!(Basemap::world().countries().len(), 177);
    }

    #[test]
    fn rejects_invalid_input() {
        assert!(Basemap::parse(b"not json").is_err());
    }
}
