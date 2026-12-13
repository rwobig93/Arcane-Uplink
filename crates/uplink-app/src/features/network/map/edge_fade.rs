//! The fade past the world border: where the canvas shows more than the world, a ghost copy of
//! the map continues sideways (longitude wraps) and a plain strip continues over the poles, each
//! dissolving into the card background. It is drawn into the cached basemap, so it costs nothing
//! while the map is idle.

use iced::widget::canvas::{
    fill::Rule, gradient::Linear, Fill, Frame, Gradient, Path, Stroke, Style,
};
use iced::{Color, Point, Rectangle, Size};

use super::basemap::Basemap;
use super::projection::{GeoBounds, GeoPoint, Viewport};

/// Widest the fade grows, in pixels at full mark scale.
const MAX_DISTANCE_PX: f32 = 140.0;
/// Widest the fade grows relative to the canvas width.
const MAX_DISTANCE_RATIO: f32 = 0.18;
/// Below this canvas height only the gradient strips are drawn, not the ghost land.
const MIN_GHOST_HEIGHT: f32 = 90.0;
/// Border distances under this many pixels are rounding noise, not a visible edge.
const EDGE_EPSILON_PX: f64 = 0.5;
/// Longitude span of the world, the offset of a wrapped copy.
const WORLD_SPAN: f64 = 360.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    West,
    East,
    North,
    South,
}

/// One fading region, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeBand {
    pub side: Side,
    /// The visible part: clipped to the canvas, never reaching back into the world.
    pub rect: Rectangle,
    /// Coordinate of the world border along the fade axis (x for west and east, y otherwise).
    pub inner_edge: f32,
    /// Degrees of longitude a wrapped copy of the world is moved by; 0 for the poles.
    pub lon_shift: f64,
}

impl FadeBand {
    /// Whether the band continues the land sideways rather than showing plain ocean.
    pub fn wraps(&self) -> bool {
        self.lon_shift != 0.0
    }

    /// Gradient axis from the border (opaque) outward over `distance` pixels.
    fn axis(&self, distance: f32) -> (Point, Point) {
        let rect = self.rect;
        match self.side {
            Side::West => (
                Point::new(self.inner_edge, rect.y),
                Point::new(self.inner_edge - distance, rect.y),
            ),
            Side::East => (
                Point::new(self.inner_edge, rect.y),
                Point::new(self.inner_edge + distance, rect.y),
            ),
            Side::North => (
                Point::new(rect.x, self.inner_edge),
                Point::new(rect.x, self.inner_edge - distance),
            ),
            Side::South => (
                Point::new(rect.x, self.inner_edge),
                Point::new(rect.x, self.inner_edge + distance),
            ),
        }
    }

    /// The part of the world, before shifting, that this band shows a copy of.
    fn source_bounds(&self, viewport: &Viewport, size: Size) -> GeoBounds {
        let top_left = viewport.unproject(
            super::projection::ScreenPoint::new(f64::from(self.rect.x), f64::from(self.rect.y)),
            size,
        );
        let bottom_right = viewport.unproject(
            super::projection::ScreenPoint::new(
                f64::from(self.rect.x + self.rect.width),
                f64::from(self.rect.y + self.rect.height),
            ),
            size,
        );
        GeoBounds {
            west: top_left.lon - self.lon_shift,
            south: bottom_right.lat,
            east: bottom_right.lon - self.lon_shift,
            north: top_left.lat,
        }
    }
}

/// The colours the fade is drawn in; each fades to its own fully transparent form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeColors {
    pub ocean: Color,
    pub land: Color,
    pub outline: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeFade {
    pub distance_px: f32,
}

impl EdgeFade {
    /// A fade sized for a canvas: a fraction of its width, capped, and shrunk with the marks on a
    /// small one.
    pub fn for_canvas(size: Size, mark_scale: f32) -> Self {
        Self {
            distance_px: (size.width * MAX_DISTANCE_RATIO).min(MAX_DISTANCE_PX * mark_scale),
        }
    }

    /// Every region past the world border the canvas shows.
    pub fn bands(&self, viewport: &Viewport, size: Size) -> Vec<FadeBand> {
        let mut bands = Vec::new();
        if size.width <= 0.0 || size.height <= 0.0 || self.distance_px <= 0.0 {
            return bands;
        }
        let at = |lon: f64, lat: f64| viewport.project(GeoPoint::new(lon, lat), size);
        let (west, north) = {
            let p = at(-180.0, 90.0);
            (p.x, p.y)
        };
        let (east, south) = {
            let p = at(180.0, -90.0);
            (p.x, p.y)
        };
        let (width, height) = (f64::from(size.width), f64::from(size.height));
        let reach = f64::from(self.distance_px);
        let world_top = north.max(0.0);
        let world_bottom = south.min(height);
        let world_left = west.max(0.0);
        let world_right = east.min(width);

        if west > EDGE_EPSILON_PX && world_bottom > world_top {
            bands.push(band(
                Side::West,
                (west - reach).max(0.0),
                world_top,
                west.min(width),
                world_bottom,
                west,
                -WORLD_SPAN,
            ));
        }
        if east < width - EDGE_EPSILON_PX && world_bottom > world_top {
            bands.push(band(
                Side::East,
                east.max(0.0),
                world_top,
                (east + reach).min(width),
                world_bottom,
                east,
                WORLD_SPAN,
            ));
        }
        if north > EDGE_EPSILON_PX && world_right > world_left {
            bands.push(band(
                Side::North,
                world_left,
                (north - reach).max(0.0),
                world_right,
                north.min(height),
                north,
                0.0,
            ));
        }
        if south < height - EDGE_EPSILON_PX && world_right > world_left {
            bands.push(band(
                Side::South,
                world_left,
                south.max(0.0),
                world_right,
                (south + reach).min(height),
                south,
                0.0,
            ));
        }
        bands.retain(|b| b.rect.width > 0.0 && b.rect.height > 0.0);
        bands
    }

    /// Draws the bands under the real map: ocean first, then the ghost land of the wrapped
    /// copies.
    pub fn draw(
        &self,
        frame: &mut Frame,
        viewport: &Viewport,
        size: Size,
        colors: &FadeColors,
        outline_width: f32,
        min_step: f64,
    ) {
        let bands = self.bands(viewport, size);
        for band in &bands {
            frame.fill_rectangle(
                band.rect.position(),
                band.rect.size(),
                fading(band, self.distance_px, colors.ocean),
            );
        }
        if size.height < MIN_GHOST_HEIGHT {
            return;
        }
        for band in bands.iter().filter(|b| b.wraps()) {
            let cull = band.source_bounds(viewport, size);
            let path =
                Basemap::world().outline_path(viewport, size, &cull, band.lon_shift, min_step);
            self.draw_ghost(frame, band, &path, colors, outline_width);
        }
    }

    fn draw_ghost(
        &self,
        frame: &mut Frame,
        band: &FadeBand,
        path: &Path,
        colors: &FadeColors,
        outline_width: f32,
    ) {
        frame.fill(
            path,
            Fill {
                style: gradient(band, self.distance_px, colors.land),
                rule: Rule::EvenOdd,
            },
        );
        frame.stroke(
            path,
            Stroke {
                style: gradient(band, self.distance_px, colors.outline),
                width: outline_width,
                ..Stroke::default()
            },
        );
    }
}

fn band(
    side: Side,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    inner_edge: f64,
    lon_shift: f64,
) -> FadeBand {
    FadeBand {
        side,
        rect: Rectangle::new(
            Point::new(left as f32, top as f32),
            Size::new(
                (right - left).max(0.0) as f32,
                (bottom - top).max(0.0) as f32,
            ),
        ),
        inner_edge: inner_edge as f32,
        lon_shift,
    }
}

fn gradient(band: &FadeBand, distance: f32, color: Color) -> Style {
    let (from, to) = band.axis(distance);
    Style::Gradient(Gradient::Linear(
        Linear::new(from, to)
            .add_stop(0.0, color)
            .add_stop(1.0, Color { a: 0.0, ..color }),
    ))
}

fn fading(band: &FadeBand, distance: f32, color: Color) -> Fill {
    Fill {
        style: gradient(band, distance, color),
        ..Fill::default()
    }
}

#[cfg(test)]
mod tests {
    use iced::Vector;

    use super::*;
    use crate::features::network::map::projection::MAX_ZOOM;

    const SIZE: Size = Size::new(900.0, 460.0);

    fn fade() -> EdgeFade {
        EdgeFade { distance_px: 140.0 }
    }

    fn sides(bands: &[FadeBand]) -> Vec<Side> {
        bands.iter().map(|b| b.side).collect()
    }

    #[test]
    fn home_shows_only_the_north_strip_the_canvas_height_leaves() {
        let bands = fade().bands(&Viewport::home(), SIZE);
        assert_eq!(sides(&bands), vec![Side::North]);
        let north = bands[0];
        assert_eq!(north.rect.y, 0.0);
        assert!((north.rect.y + north.rect.height - north.inner_edge).abs() < 1e-3);
        assert!(!north.wraps());
    }

    #[test]
    fn panned_to_the_east_border_a_wrap_band_starts_at_the_border() {
        let viewport = Viewport::home().panned(Vector::new(-100_000.0, 0.0), SIZE);
        let bands = fade().bands(&viewport, SIZE);
        let east = bands.iter().find(|b| b.side == Side::East).expect("east");
        assert!((east.inner_edge - 450.0).abs() < 1e-3);
        assert!((east.rect.x - 450.0).abs() < 1e-3);
        assert!((east.rect.width - 140.0).abs() < 1e-3);
        assert_eq!(east.lon_shift, 360.0);
        assert!(bands.iter().all(|b| b.side != Side::West));
    }

    #[test]
    fn panned_to_the_north_pole_a_strip_fills_the_fade_distance() {
        let viewport = Viewport::home()
            .zoomed(4.0)
            .panned(Vector::new(0.0, 100_000.0), SIZE);
        let bands = fade().bands(&viewport, SIZE);
        let north = bands.iter().find(|b| b.side == Side::North).expect("north");
        assert!((north.rect.height - 140.0).abs() < 1e-3);
        assert!((north.inner_edge - 230.0).abs() < 1e-3);
    }

    #[test]
    fn zoomed_into_the_world_centre_has_no_bands() {
        let viewport = Viewport::home().zoomed(MAX_ZOOM);
        assert!(fade().bands(&viewport, SIZE).is_empty());
    }

    #[test]
    fn bands_stay_inside_the_canvas() {
        let moves = [
            (-100_000.0, 0.0),
            (100_000.0, 0.0),
            (0.0, 100_000.0),
            (0.0, -100_000.0),
        ];
        for zoom in [1.0, 2.5, 9.0] {
            for (x, y) in moves {
                let viewport = Viewport::home()
                    .zoomed(zoom)
                    .panned(Vector::new(x, y), SIZE);
                for band in fade().bands(&viewport, SIZE) {
                    let r = band.rect;
                    assert!(r.x >= 0.0 && r.y >= 0.0, "{band:?}");
                    assert!(r.x + r.width <= SIZE.width + 1e-3, "{band:?}");
                    assert!(r.y + r.height <= SIZE.height + 1e-3, "{band:?}");
                }
            }
        }
    }

    #[test]
    fn a_zero_sized_canvas_has_no_bands() {
        for size in [Size::ZERO, Size::new(0.0, 300.0), Size::new(300.0, 0.0)] {
            assert!(fade().bands(&Viewport::home(), size).is_empty());
        }
    }

    #[test]
    fn the_distance_follows_the_canvas_and_the_mark_scale() {
        assert_eq!(EdgeFade::for_canvas(SIZE, 1.0).distance_px, 140.0);
        let small = EdgeFade::for_canvas(Size::new(300.0, 200.0), 0.5);
        assert!((small.distance_px - 54.0).abs() < 1e-3);
    }
}
