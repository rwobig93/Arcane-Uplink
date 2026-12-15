//! Equirectangular projection plus the map's pan/zoom transform.
//!
//! Equirectangular keeps longitude and latitude linear on screen, so pan and zoom are a plain
//! affine transform with an exact inverse for hit testing, and the poles need no clamping.
//! Screen maths runs in `f64` so a project/unproject round trip is lossless; drawing converts
//! to `f32` only at the last step.

use iced::{Point, Size, Vector};

/// Longitude and latitude in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoPoint {
    pub lon: f64,
    pub lat: f64,
}

impl GeoPoint {
    pub const fn new(lon: f64, lat: f64) -> Self {
        Self { lon, lat }
    }
}

/// Canvas-relative pixel position kept in `f64`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenPoint {
    pub x: f64,
    pub y: f64,
}

impl ScreenPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn to_point(self) -> Point {
        Point::new(self.x as f32, self.y as f32)
    }

    pub fn distance(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

impl From<Point> for ScreenPoint {
    fn from(point: Point) -> Self {
        Self::new(f64::from(point.x), f64::from(point.y))
    }
}

/// Axis-aligned longitude/latitude box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoBounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl GeoBounds {
    #[cfg(test)]
    pub const WORLD: Self = Self {
        west: -180.0,
        south: -90.0,
        east: 180.0,
        north: 90.0,
    };

    /// Smallest box around `points`; `None` when there are none.
    pub fn around(points: impl IntoIterator<Item = GeoPoint>) -> Option<Self> {
        points.into_iter().fold(None, |acc: Option<Self>, p| {
            Some(match acc {
                None => Self {
                    west: p.lon,
                    south: p.lat,
                    east: p.lon,
                    north: p.lat,
                },
                Some(b) => Self {
                    west: b.west.min(p.lon),
                    south: b.south.min(p.lat),
                    east: b.east.max(p.lon),
                    north: b.north.max(p.lat),
                },
            })
        })
    }

    pub fn intersects(&self, other: &Self) -> bool {
        self.west <= other.east
            && other.west <= self.east
            && self.south <= other.north
            && other.south <= self.north
    }
}

pub const MIN_ZOOM: f64 = 1.0;
pub const MAX_ZOOM: f64 = 32.0;
/// Latitude band the home view fits to the canvas: drops most of Antarctica and the empty
/// high Arctic, where no endpoint ever sits, so populated land gets the space.
const HOME_SOUTH: f64 = -60.0;
const HOME_NORTH: f64 = 85.0;

/// What part of the world the canvas shows: a centre and a zoom factor over the home fit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    center: GeoPoint,
    zoom: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self::home()
    }
}

impl Viewport {
    pub fn home() -> Self {
        Self {
            center: GeoPoint::new(0.0, (HOME_SOUTH + HOME_NORTH) / 2.0),
            zoom: MIN_ZOOM,
        }
    }

    pub fn is_home(&self) -> bool {
        *self == Self::home()
    }

    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// Pixels per degree on a canvas of `size`.
    pub fn scale(&self, size: Size) -> f64 {
        let width = f64::from(size.width.max(1.0));
        let height = f64::from(size.height.max(1.0));
        (width / 360.0).min(height / (HOME_NORTH - HOME_SOUTH)) * self.zoom
    }

    pub fn project(&self, geo: GeoPoint, size: Size) -> ScreenPoint {
        let scale = self.scale(size);
        ScreenPoint::new(
            (geo.lon - self.center.lon) * scale + f64::from(size.width) / 2.0,
            (self.center.lat - geo.lat) * scale + f64::from(size.height) / 2.0,
        )
    }

    /// Inverse of [`Self::project`]; not clamped, so points off the world stay off it.
    pub fn unproject(&self, point: ScreenPoint, size: Size) -> GeoPoint {
        let scale = self.scale(size);
        GeoPoint::new(
            (point.x - f64::from(size.width) / 2.0) / scale + self.center.lon,
            self.center.lat - (point.y - f64::from(size.height) / 2.0) / scale,
        )
    }

    /// A view centred on `geo` at `zoom`.
    pub fn centered_on(geo: GeoPoint, zoom: f64) -> Self {
        Self {
            center: geo,
            zoom: zoom.clamp(MIN_ZOOM, MAX_ZOOM),
        }
        .clamped()
    }

    /// The map moved by `delta` pixels, as when dragged.
    pub fn panned(self, delta: Vector, size: Size) -> Self {
        let scale = self.scale(size);
        Self {
            center: GeoPoint::new(
                self.center.lon - f64::from(delta.x) / scale,
                self.center.lat + f64::from(delta.y) / scale,
            ),
            ..self
        }
        .clamped()
    }

    /// Zoom by `factor`, keeping the location under `anchor` where it is on screen.
    pub fn zoomed_at(self, factor: f64, anchor: ScreenPoint, size: Size) -> Self {
        let zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if zoom == self.zoom {
            return self;
        }
        let fixed = self.unproject(anchor, size);
        let next = Self { zoom, ..self };
        let scale = next.scale(size);
        Self {
            center: GeoPoint::new(
                fixed.lon - (anchor.x - f64::from(size.width) / 2.0) / scale,
                fixed.lat + (anchor.y - f64::from(size.height) / 2.0) / scale,
            ),
            zoom,
        }
        .clamped()
    }

    /// Zoom by `factor` about the current centre.
    pub fn zoomed(self, factor: f64) -> Self {
        Self {
            zoom: (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM),
            ..self
        }
    }

    /// The longitude/latitude box the canvas shows, for culling.
    #[cfg(test)]
    pub fn visible(&self, size: Size) -> GeoBounds {
        let top_left = self.unproject(ScreenPoint::new(0.0, 0.0), size);
        let bottom_right = self.unproject(
            ScreenPoint::new(f64::from(size.width), f64::from(size.height)),
            size,
        );
        GeoBounds {
            west: top_left.lon,
            south: bottom_right.lat,
            east: bottom_right.lon,
            north: top_left.lat,
        }
    }

    /// Keeps the centre on the world so it can never be dragged out of sight.
    fn clamped(self) -> Self {
        Self {
            center: GeoPoint::new(
                self.center.lon.clamp(-180.0, 180.0),
                self.center.lat.clamp(-90.0, 90.0),
            ),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size::new(900.0, 460.0);

    fn close(a: f64, b: f64, tolerance: f64) -> bool {
        (a - b).abs() <= tolerance
    }

    fn viewports() -> Vec<Viewport> {
        let home = Viewport::home();
        vec![
            home,
            home.zoomed(3.7),
            home.zoomed_at(5.0, ScreenPoint::new(120.0, 80.0), SIZE),
            home.panned(Vector::new(-213.5, 97.25), SIZE)
                .zoomed(MAX_ZOOM),
        ]
    }

    #[test]
    fn project_and_unproject_round_trip() {
        let points = [
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(18.056, 59.3247),
            GeoPoint::new(-122.4194, 37.7749),
            GeoPoint::new(179.999, -89.5),
            GeoPoint::new(-180.0, 90.0),
            GeoPoint::new(151.2093, -33.8688),
        ];
        for size in [SIZE, Size::new(320.0, 900.0), Size::new(1.0, 1.0)] {
            for viewport in viewports() {
                for point in points {
                    let back = viewport.unproject(viewport.project(point, size), size);
                    assert!(close(back.lon, point.lon, 1e-6), "{viewport:?} {point:?}");
                    assert!(close(back.lat, point.lat, 1e-6), "{viewport:?} {point:?}");
                }
            }
        }
    }

    #[test]
    fn unproject_then_project_round_trips_screen_points() {
        for viewport in viewports() {
            for (x, y) in [(0.0, 0.0), (450.0, 230.0), (899.0, 1.0), (-50.0, 600.0)] {
                let point = ScreenPoint::new(x, y);
                let back = viewport.project(viewport.unproject(point, SIZE), SIZE);
                assert!(close(back.x, x, 1e-6) && close(back.y, y, 1e-6), "{back:?}");
            }
        }
    }

    #[test]
    fn home_view_centres_the_populated_band_and_fits_the_world() {
        let home = Viewport::home();
        let centre = home.project(home.center, SIZE);
        assert!(close(centre.x, 450.0, 1e-9) && close(centre.y, 230.0, 1e-9));
        let west = home.project(GeoPoint::new(-180.0, 0.0), SIZE);
        let east = home.project(GeoPoint::new(180.0, 0.0), SIZE);
        assert!(east.x - west.x <= f64::from(SIZE.width) + 1e-9);
        let north = home.project(GeoPoint::new(0.0, HOME_NORTH), SIZE);
        let south = home.project(GeoPoint::new(0.0, HOME_SOUTH), SIZE);
        assert!(south.y - north.y <= f64::from(SIZE.height) + 1e-9);
        assert!(home.is_home());
    }

    #[test]
    fn home_view_fits_the_whole_world_centred_on_any_canvas_shape() {
        let home = Viewport::home();
        for size in [
            Size::new(200.0, 110.0),
            Size::new(1600.0, 300.0),
            Size::new(300.0, 900.0),
            SIZE,
        ] {
            let (width, height) = (f64::from(size.width), f64::from(size.height));
            let north_west = home.project(GeoPoint::new(-180.0, HOME_NORTH), size);
            let south_east = home.project(GeoPoint::new(180.0, HOME_SOUTH), size);
            assert!(north_west.x >= -1e-9 && north_west.y >= -1e-9, "{size:?}");
            assert!(
                south_east.x <= width + 1e-9 && south_east.y <= height + 1e-9,
                "{size:?}"
            );
            assert!(
                close(north_west.x, width - south_east.x, 1e-6),
                "{size:?} centred across"
            );
            assert!(
                close(north_west.y, height - south_east.y, 1e-6),
                "{size:?} centred down"
            );
            let fits_width = close(south_east.x - north_west.x, width, 1e-6);
            let fits_height = close(south_east.y - north_west.y, height, 1e-6);
            assert!(fits_width || fits_height, "{size:?} uses the space it has");
        }
    }

    #[test]
    fn north_is_up_and_east_is_right() {
        let home = Viewport::home();
        let stockholm = home.project(GeoPoint::new(18.0, 59.0), SIZE);
        let sydney = home.project(GeoPoint::new(151.0, -33.0), SIZE);
        assert!(stockholm.y < sydney.y);
        assert!(stockholm.x < sydney.x);
    }

    #[test]
    fn zoom_keeps_the_anchor_location_fixed() {
        let anchor = ScreenPoint::new(700.0, 120.0);
        let before = Viewport::home();
        let fixed = before.unproject(anchor, SIZE);
        let after = before.zoomed_at(2.5, anchor, SIZE);
        assert!(close(after.zoom(), 2.5, 1e-12));
        let moved = after.project(fixed, SIZE);
        assert!(close(moved.x, anchor.x, 1e-6) && close(moved.y, anchor.y, 1e-6));
    }

    #[test]
    fn centering_puts_the_location_in_the_middle_at_the_requested_zoom() {
        let geo = GeoPoint::new(18.0, 59.3);
        let view = Viewport::centered_on(geo, 6.0);
        let middle = view.project(geo, SIZE);
        assert!(close(middle.x, f64::from(SIZE.width) / 2.0, 1e-6));
        assert!(close(middle.y, f64::from(SIZE.height) / 2.0, 1e-6));
        assert_eq!(view.zoom(), 6.0);
        assert_eq!(Viewport::centered_on(geo, 1_000.0).zoom(), MAX_ZOOM);
    }
    #[test]
    fn zoom_is_clamped_and_a_clamped_zoom_does_not_drift() {
        let home = Viewport::home();
        assert_eq!(home.zoomed(0.1).zoom(), MIN_ZOOM);
        let max = home.zoomed(1_000.0);
        assert_eq!(max.zoom(), MAX_ZOOM);
        assert_eq!(max.zoomed_at(2.0, ScreenPoint::new(10.0, 10.0), SIZE), max);
        assert_eq!(
            home.zoomed_at(0.5, ScreenPoint::new(10.0, 10.0), SIZE),
            home
        );
    }

    #[test]
    fn dragging_moves_the_world_with_the_pointer() {
        let home = Viewport::home().zoomed(2.0);
        let probe = GeoPoint::new(10.0, 20.0);
        let before = home.project(probe, SIZE);
        let delta = Vector::new(35.0, -12.0);
        let after = home.panned(delta, SIZE).project(probe, SIZE);
        assert!(close(after.x - before.x, f64::from(delta.x), 1e-6));
        assert!(close(after.y - before.y, f64::from(delta.y), 1e-6));
    }

    #[test]
    fn pan_and_its_opposite_cancel_out() {
        let start = Viewport::home().zoomed(4.0);
        let back = start
            .panned(Vector::new(120.0, -45.0), SIZE)
            .panned(Vector::new(-120.0, 45.0), SIZE);
        assert!(close(back.center.lon, start.center.lon, 1e-9));
        assert!(close(back.center.lat, start.center.lat, 1e-9));
    }

    #[test]
    fn the_centre_cannot_leave_the_world() {
        let far = Viewport::home().panned(Vector::new(-1e6, -1e6), SIZE);
        assert_eq!(far.center, GeoPoint::new(180.0, -90.0));
        let far = Viewport::home().panned(Vector::new(1e6, 1e6), SIZE);
        assert_eq!(far.center, GeoPoint::new(-180.0, 90.0));
    }

    #[test]
    fn visible_bounds_shrink_as_the_map_zooms_in() {
        let home = Viewport::home();
        let wide = home.visible(SIZE);
        let narrow = home.zoomed(4.0).visible(SIZE);
        assert!(wide.west < narrow.west && narrow.east < wide.east);
        assert!(wide.south < narrow.south && narrow.north < wide.north);
        assert!(wide.intersects(&GeoBounds::WORLD));
    }

    #[test]
    fn bounds_around_points_and_intersection() {
        let bounds = GeoBounds::around([GeoPoint::new(10.0, -5.0), GeoPoint::new(-20.0, 40.0)])
            .expect("two points");
        assert_eq!(
            bounds,
            GeoBounds {
                west: -20.0,
                south: -5.0,
                east: 10.0,
                north: 40.0
            }
        );
        assert!(GeoBounds::around([]).is_none());
        let apart = GeoBounds {
            west: 50.0,
            south: 0.0,
            east: 60.0,
            north: 10.0,
        };
        assert!(!bounds.intersects(&apart));
    }
}
