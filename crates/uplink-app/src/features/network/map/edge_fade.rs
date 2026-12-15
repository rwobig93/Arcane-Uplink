//! The fades at the edges of the map. Where the canvas shows more than the world, a ghost copy of
//! the map continues sideways (longitude wraps) and a plain strip continues over the poles, each
//! dissolving away from the world border. Independently, everything fades out towards all four
//! canvas edges, corners included, so the map never ends in a hard line.
//!
//! The card behind the map can be translucent, so fading lowers the alpha of the map content
//! instead of painting the card colour over it. The canvas has no alpha mask, so the fade is
//! built from cells: a region is cut where its alpha profile bends, each cell is drawn
//! with one linear gradient, and a corner (fading along both axes) is cut into thin rows that
//! each carry the cross-axis alpha. Everything is drawn into cached geometry, so it costs
//! nothing while the map is idle.

use iced::widget::canvas::{
    fill::Rule, gradient::Linear, Fill, Frame, Gradient, Path, Stroke, Style,
};
use iced::{Color, Point, Rectangle, Size};

use super::basemap::Basemap;
use super::projection::{GeoBounds, GeoPoint, ScreenPoint, Viewport};

mod clip;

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
/// Rows a corner cell is cut into; more rows read smoother but cost one clipped draw each.
const CORNER_ROWS: usize = 8;
/// Alpha differences under this are flat, so the cell needs no gradient along that axis.
const FLAT_ALPHA: f32 = 1e-3;
/// Edge factors from here up draw as the unfaded element.
const FULL_FACTOR: f32 = 0.999;
/// Edge factors under this are invisible and skipped.
const GONE_FACTOR: f32 = 0.01;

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

    /// Alpha along the fade axis: opaque at the world border, clear `distance` pixels out.
    fn ramp(&self, distance: f32) -> Profile {
        let outward = match self.side {
            Side::West | Side::North => -distance,
            Side::East | Side::South => distance,
        };
        Profile::ramp(self.inner_edge, self.inner_edge + outward)
    }

    /// Alpha profiles over x and y of this band, with the canvas edge fade folded in.
    fn profiles(&self, canvas: &CanvasFade, distance: f32) -> (Profile, Profile) {
        match self.side {
            Side::West | Side::East => (canvas.x.times(&self.ramp(distance)), canvas.y.clone()),
            Side::North | Side::South => (canvas.x.clone(), canvas.y.times(&self.ramp(distance))),
        }
    }
}

/// The part of the world, before shifting by `lon_shift` degrees, that `rect` shows.
fn source_bounds(viewport: &Viewport, size: Size, rect: Rectangle, lon_shift: f64) -> GeoBounds {
    let top_left = viewport.unproject(
        ScreenPoint::new(f64::from(rect.x), f64::from(rect.y)),
        size,
    );
    let bottom_right = viewport.unproject(
        ScreenPoint::new(
            f64::from(rect.x + rect.width),
            f64::from(rect.y + rect.height),
        ),
        size,
    );
    GeoBounds {
        west: top_left.lon - lon_shift,
        south: bottom_right.lat,
        east: bottom_right.lon - lon_shift,
        north: top_left.lat,
    }
}

/// Alpha along one axis: piecewise linear through its stops, held at the end values outside them.
#[derive(Debug, Clone, PartialEq)]
struct Profile {
    stops: Vec<(f32, f32)>,
}

impl Profile {
    fn flat() -> Self {
        Self { stops: Vec::new() }
    }

    /// Clear at both ends of an axis `length` long, opaque `distance` inside each end.
    fn edges(length: f32, distance: f32) -> Self {
        let reach = distance.min(length / 2.0);
        if reach <= 0.0 {
            return Self::flat();
        }
        Self {
            stops: vec![
                (0.0, 0.0),
                (reach, 1.0),
                (length - reach, 1.0),
                (length, 0.0),
            ],
        }
    }

    /// Opaque at `opaque`, clear at `clear`, either side of it.
    fn ramp(opaque: f32, clear: f32) -> Self {
        let stops = if opaque <= clear {
            vec![(opaque, 1.0), (clear, 0.0)]
        } else {
            vec![(clear, 0.0), (opaque, 1.0)]
        };
        Self { stops }
    }

    fn at(&self, t: f32) -> f32 {
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else {
            return 1.0;
        };
        if t <= first.0 {
            return first.1;
        }
        if t >= last.0 {
            return last.1;
        }
        let next = self.stops.partition_point(|stop| stop.0 <= t);
        let (a, b) = (self.stops[next - 1], self.stops[next]);
        let span = b.0 - a.0;
        if span <= f32::EPSILON {
            return b.1;
        }
        a.1 + (b.1 - a.1) * (t - a.0) / span
    }

    /// The product of two profiles, sampled at every bend of either.
    fn times(&self, other: &Profile) -> Profile {
        let mut at: Vec<f32> = self
            .stops
            .iter()
            .chain(&other.stops)
            .map(|stop| stop.0)
            .collect();
        at.sort_by(f32::total_cmp);
        at.dedup();
        Profile {
            stops: at
                .into_iter()
                .map(|t| (t, self.at(t) * other.at(t)))
                .collect(),
        }
    }

    /// Cut points of `lo..hi` at the whole-pixel bends of this profile, ends included.
    fn splits(&self, lo: f32, hi: f32) -> Vec<f32> {
        let mut inner: Vec<f32> = self
            .stops
            .iter()
            .map(|stop| stop.0.round())
            .filter(|t| *t > lo + 0.5 && *t < hi - 0.5)
            .collect();
        inner.sort_by(f32::total_cmp);
        inner.dedup();
        let mut cuts = vec![lo];
        cuts.extend(inner);
        cuts.push(hi);
        cuts
    }
}

/// How one cell of a region is faded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CellFade {
    /// One alpha factor over the whole cell.
    Solid(f32),
    /// Alpha factor ramping linearly between two points, held beyond them.
    Linear {
        from: Point,
        to: Point,
        alpha_from: f32,
        alpha_to: f32,
    },
}

impl CellFade {
    /// `color` with this fade applied to its own alpha.
    fn style(&self, color: Color) -> Style {
        match *self {
            CellFade::Solid(factor) => Style::Solid(scaled(color, factor)),
            CellFade::Linear {
                from,
                to,
                alpha_from,
                alpha_to,
            } => Style::Gradient(Gradient::Linear(
                Linear::new(from, to)
                    .add_stop(0.0, scaled(color, alpha_from))
                    .add_stop(1.0, scaled(color, alpha_to)),
            )),
        }
    }

    fn is_clear(&self) -> bool {
        match *self {
            CellFade::Solid(factor) => factor <= 0.0,
            CellFade::Linear {
                alpha_from,
                alpha_to,
                ..
            } => alpha_from <= 0.0 && alpha_to <= 0.0,
        }
    }
}

/// A rectangle of the canvas and how it is faded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeCell {
    pub rect: Rectangle,
    pub fade: CellFade,
}

/// `color` with its alpha multiplied by `factor`.
pub fn scaled(color: Color, factor: f32) -> Color {
    Color {
        a: color.a * factor.clamp(0.0, 1.0),
        ..color
    }
}

fn rectangle(left: f32, top: f32, right: f32, bottom: f32) -> Rectangle {
    Rectangle::new(
        Point::new(left, top),
        Size::new(right - left, bottom - top),
    )
}

/// Cuts `rect` into cells over which the alpha `fx(x) * fy(y)` is one gradient each.
fn cells(rect: Rectangle, fx: &Profile, fy: &Profile) -> Vec<FadeCell> {
    let xs = fx.splits(rect.x, rect.x + rect.width);
    let ys = fy.splits(rect.y, rect.y + rect.height);
    let mut cells = Vec::new();
    for y in ys.windows(2) {
        for x in xs.windows(2) {
            let (x0, x1, y0, y1) = (x[0], x[1], y[0], y[1]);
            let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            let slopes_x = (fx.at(x1) - fx.at(x0)).abs() > FLAT_ALPHA;
            let slopes_y = (fy.at(y1) - fy.at(y0)).abs() > FLAT_ALPHA;
            match (slopes_x, slopes_y) {
                (false, false) => cells.push(FadeCell {
                    rect: rectangle(x0, y0, x1, y1),
                    fade: CellFade::Solid(fx.at(cx) * fy.at(cy)),
                }),
                (true, false) => cells.push(FadeCell {
                    rect: rectangle(x0, y0, x1, y1),
                    fade: CellFade::Linear {
                        from: Point::new(x0, cy),
                        to: Point::new(x1, cy),
                        alpha_from: fx.at(x0) * fy.at(cy),
                        alpha_to: fx.at(x1) * fy.at(cy),
                    },
                }),
                (false, true) => cells.push(FadeCell {
                    rect: rectangle(x0, y0, x1, y1),
                    fade: CellFade::Linear {
                        from: Point::new(cx, y0),
                        to: Point::new(cx, y1),
                        alpha_from: fx.at(cx) * fy.at(y0),
                        alpha_to: fx.at(cx) * fy.at(y1),
                    },
                }),
                (true, true) => {
                    let mut cuts: Vec<f32> = (0..=CORNER_ROWS)
                        .map(|row| (y0 + (y1 - y0) * row as f32 / CORNER_ROWS as f32).round())
                        .collect();
                    cuts[0] = y0;
                    cuts[CORNER_ROWS] = y1;
                    for row in cuts.windows(2) {
                        if row[1] - row[0] <= 0.0 {
                            continue;
                        }
                        let mid = (row[0] + row[1]) / 2.0;
                        let across = fy.at(mid);
                        cells.push(FadeCell {
                            rect: rectangle(x0, row[0], x1, row[1]),
                            fade: CellFade::Linear {
                                from: Point::new(x0, mid),
                                to: Point::new(x1, mid),
                                alpha_from: fx.at(x0) * across,
                                alpha_to: fx.at(x1) * across,
                            },
                        });
                    }
                }
            }
        }
    }
    cells
}

/// The fade towards the four edges of one canvas size.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasFade {
    x: Profile,
    y: Profile,
}

/// A stretch of a polyline drawn at one alpha factor: points `first..=last`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeRun {
    pub first: usize,
    pub last: usize,
    pub factor: f32,
}

impl CanvasFade {
    /// Alpha factor at `point`: 0 on a canvas edge, 1 a fade distance in.
    pub fn factor(&self, point: Point) -> f32 {
        self.x.at(point.x) * self.y.at(point.y)
    }

    /// Splits a polyline into the stretches to stroke: interior stretches stay whole, each
    /// segment inside the fade becomes a run of its own, invisible ones are dropped.
    pub fn runs(&self, points: &[Point]) -> Vec<FadeRun> {
        let mut runs: Vec<FadeRun> = Vec::new();
        for (index, pair) in points.windows(2).enumerate() {
            let middle = Point::new(
                (pair[0].x + pair[1].x) / 2.0,
                (pair[0].y + pair[1].y) / 2.0,
            );
            let factor = self.factor(middle);
            if factor >= FULL_FACTOR {
                match runs.last_mut() {
                    Some(run) if run.factor == 1.0 && run.last == index => run.last = index + 1,
                    _ => runs.push(FadeRun {
                        first: index,
                        last: index + 1,
                        factor: 1.0,
                    }),
                }
            } else if factor > GONE_FACTOR {
                runs.push(FadeRun {
                    first: index,
                    last: index + 1,
                    factor,
                });
            }
        }
        runs
    }

    /// Strokes the polyline, `style` giving the stroke style for an alpha factor.
    pub fn stroke_polyline(
        &self,
        frame: &mut Frame,
        points: &[Point],
        width: f32,
        style: impl Fn(f32) -> Style,
    ) {
        for run in self.runs(points) {
            let line = Path::new(|builder| {
                builder.move_to(points[run.first]);
                for &point in &points[run.first + 1..=run.last] {
                    builder.line_to(point);
                }
            });
            frame.stroke(
                &line,
                Stroke {
                    style: style(run.factor),
                    width,
                    ..Stroke::default()
                },
            );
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

/// Where the world border sits in canvas pixels, unclamped.
struct WorldEdges {
    west: f64,
    north: f64,
    east: f64,
    south: f64,
}

impl WorldEdges {
    fn of(viewport: &Viewport, size: Size) -> Self {
        let at = |lon: f64, lat: f64| viewport.project(GeoPoint::new(lon, lat), size);
        let top_left = at(-180.0, 90.0);
        let bottom_right = at(180.0, -90.0);
        Self {
            west: top_left.x,
            north: top_left.y,
            east: bottom_right.x,
            south: bottom_right.y,
        }
    }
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

    /// The fade towards the canvas edges for a canvas of `size`.
    pub fn canvas(&self, size: Size) -> CanvasFade {
        CanvasFade {
            x: Profile::edges(size.width, self.distance_px),
            y: Profile::edges(size.height, self.distance_px),
        }
    }

    /// The canvas cut into cells, each faded towards the canvas edges: the full-strength
    /// middle, a strip per edge and the rows of each corner.
    #[cfg(test)]
    pub fn canvas_cells(&self, size: Size) -> Vec<FadeCell> {
        if size.width <= 0.0 || size.height <= 0.0 {
            return Vec::new();
        }
        let canvas = self.canvas(size);
        cells(
            Rectangle::new(Point::ORIGIN, size),
            &canvas.x,
            &canvas.y,
        )
    }

    /// Every region past the world border the canvas shows.
    pub fn bands(&self, viewport: &Viewport, size: Size) -> Vec<FadeBand> {
        let mut bands = Vec::new();
        if size.width <= 0.0 || size.height <= 0.0 || self.distance_px <= 0.0 {
            return bands;
        }
        let WorldEdges {
            west,
            north,
            east,
            south,
        } = WorldEdges::of(viewport, size);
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

    /// The part of the canvas the world covers, if any.
    fn world_rect(viewport: &Viewport, size: Size) -> Option<Rectangle> {
        let edges = WorldEdges::of(viewport, size);
        let left = edges.west.max(0.0) as f32;
        let top = edges.north.max(0.0) as f32;
        let right = edges.east.min(f64::from(size.width)) as f32;
        let bottom = edges.south.min(f64::from(size.height)) as f32;
        (right > left && bottom > top).then(|| rectangle(left, top, right, bottom))
    }

    /// Draws the whole basemap: the ocean and the ghost copies past the world border, then the
    /// map itself, everything fading out towards the canvas edges.
    pub fn draw(
        &self,
        frame: &mut Frame,
        viewport: &Viewport,
        size: Size,
        colors: &FadeColors,
        outline_width: f32,
        min_step: f64,
    ) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let canvas = self.canvas(size);
        let bands = self.bands(viewport, size);

        if let Some(world) = Self::world_rect(viewport, size) {
            fill_ocean(frame, world, &canvas.x, &canvas.y, colors.ocean);
        }
        for band in &bands {
            let (fx, fy) = band.profiles(&canvas, self.distance_px);
            fill_ocean(frame, band.rect, &fx, &fy, colors.ocean);
        }

        let land = Land {
            viewport,
            size,
            colors,
            outline_width,
            min_step,
        };
        if size.height >= MIN_GHOST_HEIGHT {
            for band in bands.iter().filter(|b| b.wraps()) {
                let (fx, fy) = band.profiles(&canvas, self.distance_px);
                land.draw(frame, band.rect, &fx, &fy, band.lon_shift);
            }
        }
        land.draw(
            frame,
            Rectangle::new(Point::ORIGIN, size),
            &canvas.x,
            &canvas.y,
            0.0,
        );
    }
}

/// The land fill and outlines of the world, drawn cell by cell through a fade.
struct Land<'a> {
    viewport: &'a Viewport,
    size: Size,
    colors: &'a FadeColors,
    outline_width: f32,
    min_step: f64,
}

impl Land<'_> {
    /// Draws the world, moved by `lon_shift` degrees, through `fx(x) * fy(y)` over `rect`. Each
    /// cell gets only the outline geometry inside it.
    fn draw(&self, frame: &mut Frame, rect: Rectangle, fx: &Profile, fy: &Profile, lon_shift: f64) {
        let cull = source_bounds(self.viewport, self.size, rect, lon_shift);
        let rings = Basemap::world().outline_rings(
            self.viewport,
            self.size,
            &cull,
            lon_shift,
            self.min_step,
        );
        for cell in cells(rect, fx, fy) {
            if cell.fade.is_clear() {
                continue;
            }
            let fill = Path::new(|builder| {
                for ring in &rings {
                    let part = clip::polygon(ring, cell.rect);
                    if part.len() < 3 {
                        continue;
                    }
                    builder.move_to(part[0]);
                    for &point in &part[1..] {
                        builder.line_to(point);
                    }
                    builder.close();
                }
            });
            let outline = Path::new(|builder| {
                for ring in &rings {
                    for run in clip::outline(ring, cell.rect) {
                        if run.len() < 2 {
                            continue;
                        }
                        builder.move_to(run[0]);
                        for &point in &run[1..] {
                            builder.line_to(point);
                        }
                    }
                }
            });
            frame.fill(
                &fill,
                Fill {
                    style: cell.fade.style(self.colors.land),
                    rule: Rule::EvenOdd,
                },
            );
            frame.stroke(
                &outline,
                Stroke {
                    style: cell.fade.style(self.colors.outline),
                    width: self.outline_width,
                    ..Stroke::default()
                },
            );
        }
    }
}

fn fill_ocean(frame: &mut Frame, rect: Rectangle, fx: &Profile, fy: &Profile, color: Color) {
    for cell in cells(rect, fx, fy) {
        if cell.fade.is_clear() {
            continue;
        }
        frame.fill_rectangle(
            cell.rect.position(),
            cell.rect.size(),
            Fill {
                style: cell.fade.style(color),
                ..Fill::default()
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

    /// Alpha factor of the cell that holds `at`, as the gradient or solid fill gives it there.
    fn alpha_at(cells: &[FadeCell], at: Point) -> f32 {
        let cell = cells
            .iter()
            .find(|c| {
                at.x >= c.rect.x
                    && at.x <= c.rect.x + c.rect.width
                    && at.y >= c.rect.y
                    && at.y <= c.rect.y + c.rect.height
            })
            .expect("a cell holds the point");
        match cell.fade {
            CellFade::Solid(factor) => factor,
            CellFade::Linear {
                from,
                to,
                alpha_from,
                alpha_to,
            } => {
                let axis = Vector::new(to.x - from.x, to.y - from.y);
                let along = ((at.x - from.x) * axis.x + (at.y - from.y) * axis.y)
                    / (axis.x * axis.x + axis.y * axis.y);
                alpha_from + (alpha_to - alpha_from) * along.clamp(0.0, 1.0)
            }
        }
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
            assert!(fade().canvas_cells(size).is_empty());
        }
    }

    #[test]
    fn the_distance_follows_the_canvas_and_the_mark_scale() {
        assert_eq!(EdgeFade::for_canvas(SIZE, 1.0).distance_px, 140.0);
        let small = EdgeFade::for_canvas(Size::new(300.0, 200.0), 0.5);
        assert!((small.distance_px - 54.0).abs() < 1e-3);
    }

    #[test]
    fn the_canvas_cells_tile_the_canvas_exactly() {
        for size in [SIZE, Size::new(200.0, 110.0), Size::new(120.0, 400.0)] {
            let distance = EdgeFade::for_canvas(size, 0.4).distance_px;
            let cells = EdgeFade {
                distance_px: distance,
            }
            .canvas_cells(size);
            let area: f32 = cells.iter().map(|c| c.rect.width * c.rect.height).sum();
            assert!((area - size.width * size.height).abs() < 1.0, "{size:?}");
            assert!(cells
                .iter()
                .all(|c| c.rect.width > 0.0 && c.rect.height > 0.0));
        }
    }

    #[test]
    fn every_canvas_edge_and_corner_fades_to_clear_and_the_middle_stays_solid() {
        let cells = fade().canvas_cells(SIZE);
        let (w, h) = (SIZE.width, SIZE.height);
        let clear = [
            Point::new(0.0, h / 2.0),
            Point::new(w, h / 2.0),
            Point::new(w / 2.0, 0.0),
            Point::new(w / 2.0, h),
            Point::new(0.0, 0.0),
            Point::new(w, 0.0),
            Point::new(0.0, h),
            Point::new(w, h),
        ];
        for at in clear {
            assert!(alpha_at(&cells, at) < 0.07, "{at:?}");
        }
        assert_eq!(alpha_at(&cells, Point::new(w / 2.0, h / 2.0)), 1.0);
        assert_eq!(alpha_at(&cells, Point::new(141.0, 141.0)), 1.0);
        let mid = alpha_at(&cells, Point::new(70.0, h / 2.0));
        assert!((mid - 0.5).abs() < 1e-3, "{mid}");
    }

    #[test]
    fn a_corner_fades_along_both_axes() {
        let cells = fade().canvas_cells(SIZE);
        let corner = alpha_at(&cells, Point::new(70.0, 70.0));
        assert!(
            (corner - 0.25).abs() < 0.07,
            "half way in on both axes is about a quarter: {corner}"
        );
        let along_top = alpha_at(&cells, Point::new(450.0, 70.0));
        assert!((along_top - 0.5).abs() < 1e-3, "{along_top}");
        let next_to_strip = alpha_at(&cells, Point::new(139.0, 70.0));
        assert!((next_to_strip - 0.5).abs() < 0.07, "{next_to_strip}");
    }

    #[test]
    fn the_widget_minimum_keeps_a_solid_middle() {
        let size = Size::new(200.0, 110.0);
        let fade = EdgeFade::for_canvas(size, 0.4);
        assert!((fade.distance_px - 36.0).abs() < 1e-3);
        let cells = fade.canvas_cells(size);
        assert_eq!(alpha_at(&cells, Point::new(100.0, 55.0)), 1.0);
        assert!(alpha_at(&cells, Point::new(0.0, 55.0)) < 1e-3);
        assert!(alpha_at(&cells, Point::new(100.0, 0.0)) < 1e-3);
    }

    #[test]
    fn a_canvas_narrower_than_two_fades_meets_in_the_middle() {
        let size = Size::new(60.0, 400.0);
        let cells = EdgeFade { distance_px: 140.0 }.canvas_cells(size);
        assert_eq!(alpha_at(&cells, Point::new(30.0, 200.0)), 1.0);
        assert!(alpha_at(&cells, Point::new(0.0, 200.0)) < 1e-3);
        assert!(alpha_at(&cells, Point::new(60.0, 200.0)) < 1e-3);
    }

    #[test]
    fn a_wrapped_band_fades_with_both_the_border_and_the_canvas_edge() {
        let viewport = Viewport::home().panned(Vector::new(-100_000.0, 0.0), SIZE);
        let fade = fade();
        let canvas = fade.canvas(SIZE);
        let east = fade
            .bands(&viewport, SIZE)
            .into_iter()
            .find(|b| b.side == Side::East)
            .expect("east");
        let (fx, fy) = east.profiles(&canvas, fade.distance_px);
        assert!((fx.at(450.0) - 1.0).abs() < 1e-3, "opaque at the border");
        assert!(fx.at(590.0) < 1e-3, "clear a fade distance out");
        assert!((fy.at(230.0) - 1.0).abs() < 1e-3);
        assert!(fy.at(0.0) < 1e-3, "the top canvas edge still fades");
        assert!(fy.at(30.0) < 0.3);
        let inside = cells(east.rect, &fx, &fy);
        assert!(inside.iter().any(|c| !c.fade.is_clear()));
    }

    #[test]
    fn edge_factors_follow_the_distance_to_the_nearest_edge() {
        let canvas = fade().canvas(SIZE);
        assert_eq!(canvas.factor(Point::new(450.0, 230.0)), 1.0);
        assert_eq!(canvas.factor(Point::new(0.0, 230.0)), 0.0);
        assert_eq!(canvas.factor(Point::new(450.0, 0.0)), 0.0);
        assert!((canvas.factor(Point::new(70.0, 230.0)) - 0.5).abs() < 1e-3);
        assert!((canvas.factor(Point::new(70.0, 70.0)) - 0.25).abs() < 1e-3);
        let flat = EdgeFade { distance_px: 0.0 }.canvas(SIZE);
        assert_eq!(flat.factor(Point::new(0.0, 0.0)), 1.0);
    }

    #[test]
    fn a_polyline_keeps_its_interior_whole_and_fades_the_ends_segment_by_segment() {
        let canvas = fade().canvas(SIZE);
        let points = [
            Point::new(10.0, 230.0),
            Point::new(60.0, 230.0),
            Point::new(130.0, 230.0),
            Point::new(300.0, 230.0),
            Point::new(450.0, 230.0),
            Point::new(800.0, 230.0),
            Point::new(890.0, 230.0),
        ];
        let runs = canvas.runs(&points);
        let whole: Vec<_> = runs.iter().filter(|r| r.factor == 1.0).collect();
        assert_eq!(whole.len(), 1);
        assert_eq!((whole[0].first, whole[0].last), (2, 5));
        let faded: Vec<_> = runs.iter().filter(|r| r.factor < 1.0).collect();
        assert!(faded.iter().all(|r| r.last == r.first + 1));
        assert!(faded.iter().any(|r| r.first == 0) && faded.iter().any(|r| r.first == 1));
        assert!(faded.iter().any(|r| r.first == 5));
        assert!(faded.iter().all(|r| r.factor > GONE_FACTOR));
    }

    #[test]
    fn a_polyline_on_the_canvas_edge_is_dropped() {
        let canvas = fade().canvas(SIZE);
        let points = [Point::new(0.0, 10.0), Point::new(0.0, 200.0)];
        assert!(canvas.runs(&points).is_empty());
        assert!(canvas.runs(&points[..1]).is_empty());
    }
}
