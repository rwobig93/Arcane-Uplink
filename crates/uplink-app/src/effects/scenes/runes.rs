//! Arcane theme scene: rune rings with neon colour flowing along the strokes.
//!
//! Geometry is built as plain data ([`Runes::layout`]) and then painted, so the
//! colour phase and the quality tiers can be tested without a renderer.

use std::f32::consts::{FRAC_PI_2, TAU};

use iced::widget::canvas::{Frame, LineCap, Path, Stroke};
use iced::{Color, Point, Size};

use super::rune_glyphs::{Stroke as GlyphStroke, GLYPHS};
use crate::effects::scene::{AmbientScene, SceneParams, SCENE_TIME_WRAP};
use crate::effects::tier::Quality;
use crate::theme::Palette;

const DEFAULT_RINGS: f32 = 2.0;
const DEFAULT_ROTATION_SPEED: f32 = 0.04;
const DEFAULT_CYCLE_S: f32 = 8.0;
/// Phase distance covered by one full turn of a ring.
const RING_PHASE_SPAN: f32 = 1.0;
/// Phase distance covered along a single glyph stroke.
const GLYPH_PHASE_SPAN: f32 = 0.08;
const SCATTER_HIGH: usize = 14;
const SCATTER_LOW: usize = 3;
/// Overall stroke strength so runes stay behind text rather than competing with it.
const STROKE_STRENGTH: f32 = 0.5;
/// Height of the top band (page titles, tab strips) where strokes are damped further.
const HEADER_BAND: f32 = 130.0;
const HEADER_STRENGTH: f32 = 0.3;

/// Vertices of a [`Line`]; single segments are stored inline so they need no heap allocation.
#[derive(Debug, Clone, PartialEq)]
pub enum Points {
    Segment([Point; 2]),
    Poly(Vec<Point>),
}

impl Points {
    pub fn as_slice(&self) -> &[Point] {
        match self {
            Self::Segment(p) => p,
            Self::Poly(p) => p,
        }
    }
}

/// A painted line: a polyline with one colour.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub points: Points,
    pub color: Color,
    pub width: f32,
}

thread_local! {
    /// Line buffer reused across frames so the outer vector is not reallocated each draw.
    static SCRATCH: std::cell::RefCell<Vec<Line>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Where and how a glyph is placed.
struct Placement {
    at: Point,
    rotation: f32,
    size: f32,
    width: f32,
    alpha: f32,
}

/// Rune rings, a faint outline per ring and scattered runes.
#[derive(Debug, Default)]
pub struct Runes;

impl Runes {
    pub const ID: &'static str = "runes";

    /// Colour of the neon gradient at `phase` (any real; wraps at 1): accent,
    /// accent2, glow, back to accent.
    pub fn flow_color(palette: &Palette, phase: f32) -> Color {
        let stops = [palette.accent, palette.accent2, palette.glow];
        let p = phase.rem_euclid(1.0) * stops.len() as f32;
        let i = (p.floor() as usize).min(stops.len() - 1);
        let f = p - i as f32;
        let (a, b) = (stops[i], stops[(i + 1) % stops.len()]);
        Color {
            r: a.r + (b.r - a.r) * f,
            g: a.g + (b.g - a.g) * f,
            b: a.b + (b.b - a.b) * f,
            a: 1.0,
        }
    }

    /// Rounds `seconds` so a whole number of periods fits the scene time wrap.
    fn loop_period(seconds: f32) -> f32 {
        let wrap = SCENE_TIME_WRAP as f32;
        let periods = (wrap / seconds.max(0.5)).round().max(1.0);
        wrap / periods
    }

    /// Rotation in radians at `t`, quantised to whole turns per time wrap so
    /// the motion is seamless when scene time wraps.
    fn rotation(speed: f32, t: f32) -> f32 {
        let wrap = SCENE_TIME_WRAP as f32;
        let turns = (speed.abs() * wrap / TAU).round();
        TAU * turns * speed.signum() * t / wrap
    }

    /// Stroke alpha multiplier for a line starting at height `y`: damped in the header band
    /// and blending to the body strength below it.
    fn strength_at(y: f32) -> f32 {
        let k = (y / HEADER_BAND).clamp(0.0, 1.0);
        let k = k * k * (3.0 - 2.0 * k);
        STROKE_STRENGTH * (HEADER_STRENGTH + (1.0 - HEADER_STRENGTH) * k)
    }

    /// Every line of the scene at `t`, in paint order.
    pub fn layout(&self, size: Size, t: f32, palette: &Palette, params: &SceneParams) -> Vec<Line> {
        let mut lines = Vec::new();
        self.layout_into(&mut lines, size, t, palette, params);
        lines
    }

    /// Clears `lines` and fills it with every line of the scene at `t`.
    pub fn layout_into(
        &self,
        lines: &mut Vec<Line>,
        size: Size,
        t: f32,
        palette: &Palette,
        params: &SceneParams,
    ) {
        lines.clear();
        let high = params.quality == Quality::High;
        let rings = params.get_clamped("rings", DEFAULT_RINGS, 1.0, 3.0).round() as usize;
        let rings = if high { rings } else { 1 };
        let cycle = Self::loop_period(params.get_clamped("cycle_s", DEFAULT_CYCLE_S, 2.0, 60.0));
        let speed = params.get_clamped("rotation_speed", DEFAULT_ROTATION_SPEED, -0.5, 0.5);
        let flow = t / cycle;

        let min_dim = size.width.min(size.height);
        let center = Point::new(size.width / 2.0, size.height / 2.0);
        let radius = min_dim * 0.46;
        let width = (min_dim / 450.0).clamp(1.0, 3.0);

        for ring in 0..rings {
            let outer = ring % 2 == 0;
            let r = radius * (1.0 - 0.27 * ring as f32);
            let count = if outer {
                GLYPHS.len()
            } else {
                GLYPHS.len() / 2
            };
            let direction = if outer { 1.0 } else { -1.0 };
            let spin = Self::rotation(speed, t) * direction;
            let glyph_size = r * if outer { 0.17 } else { 0.2 };

            Self::push_outline(
                lines,
                center,
                r * 0.86,
                flow,
                palette,
                high,
                width * 0.6,
            );
            Self::push_outline(
                lines,
                center,
                r * 1.14,
                flow,
                palette,
                high,
                width * 0.6,
            );

            for slot in 0..count {
                let turn = slot as f32 / count as f32;
                let angle = turn * TAU + spin - FRAC_PI_2;
                let placement = Placement {
                    at: Point::new(center.x + angle.cos() * r, center.y + angle.sin() * r),
                    rotation: angle + FRAC_PI_2,
                    size: glyph_size,
                    width,
                    alpha: 0.9,
                };
                let glyph = &GLYPHS[(slot * GLYPHS.len() / count + ring * 5) % GLYPHS.len()];
                let base = turn * RING_PHASE_SPAN * direction;
                Self::push_glyph(
                    lines,
                    glyph.strokes,
                    &placement,
                    |along| base + along * GLYPH_PHASE_SPAN - flow,
                    palette,
                    high,
                );
            }
        }

        let scatter = if high { SCATTER_HIGH } else { SCATTER_LOW };
        for i in 0..scatter {
            let (hx, hy, hz) = hash3(i as u32);
            let pulse = 0.5 + 0.5 * (TAU * (flow + hz)).sin();
            let placement = Placement {
                at: Point::new(
                    size.width * (0.04 + 0.92 * hx),
                    size.height * (0.04 + 0.92 * hy),
                ),
                rotation: (hz - 0.5) * 0.8,
                size: min_dim * (0.035 + 0.03 * hx),
                width: width * 0.8,
                alpha: 0.2 + 0.4 * pulse,
            };
            Self::push_glyph(
                lines,
                GLYPHS[(i * 7) % GLYPHS.len()].strokes,
                &placement,
                |along| hz + along * GLYPH_PHASE_SPAN - flow,
                palette,
                high,
            );
        }
    }

    fn push_outline(
        lines: &mut Vec<Line>,
        center: Point,
        r: f32,
        flow: f32,
        palette: &Palette,
        high: bool,
        width: f32,
    ) {
        if !high {
            let color = Color {
                a: 0.35,
                ..Self::flow_color(palette, -flow)
            };
            let points = (0..=24)
                .map(|i| {
                    let a = i as f32 / 24.0 * TAU;
                    Point::new(center.x + a.cos() * r, center.y + a.sin() * r)
                })
                .collect();
            lines.push(Line {
                points: Points::Poly(points),
                color,
                width,
            });
            return;
        }
        let steps = 48;
        let at = |i: usize| {
            let a = i as f32 / steps as f32 * TAU;
            Point::new(center.x + a.cos() * r, center.y + a.sin() * r)
        };
        for i in 0..steps {
            let phase = i as f32 / steps as f32 - flow;
            let mut color = Self::flow_color(palette, phase);
            color.a = 0.35;
            lines.push(Line {
                points: Points::Segment([at(i), at(i + 1)]),
                color,
                width,
            });
        }
    }

    /// Adds `strokes` placed per `placement`. `phase` maps the progress along a
    /// stroke (0..1) to a gradient phase. High quality colours each segment,
    /// low quality uses one colour per stroke.
    fn push_glyph(
        lines: &mut Vec<Line>,
        strokes: &[GlyphStroke],
        placement: &Placement,
        phase: impl Fn(f32) -> f32,
        palette: &Palette,
        high: bool,
    ) {
        let (sin, cos) = placement.rotation.sin_cos();
        let place = |(u, v): (f32, f32)| {
            let (x, y) = ((u - 0.5) * placement.size, (v - 0.5) * placement.size);
            Point::new(
                placement.at.x + x * cos - y * sin,
                placement.at.y + x * sin + y * cos,
            )
        };
        for stroke in strokes {
            let points: Vec<Point> = stroke.iter().copied().map(place).collect();
            let last = stroke.len() - 1;
            let color_at = |progress: f32| Color {
                a: placement.alpha,
                ..Self::flow_color(palette, phase(progress))
            };
            if high {
                for i in 0..last {
                    lines.push(Line {
                        points: Points::Segment([points[i], points[i + 1]]),
                        color: color_at(i as f32 / last as f32),
                        width: placement.width,
                    });
                }
            } else {
                lines.push(Line {
                    points: Points::Poly(points),
                    color: color_at(0.5),
                    width: placement.width,
                });
            }
        }
    }
}

/// Deterministic pseudo-random triple in 0..1 for scattered rune `i`.
fn hash3(i: u32) -> (f32, f32, f32) {
    let mut x = i.wrapping_mul(0x9E37_79B9).wrapping_add(0x85EB_CA6B);
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        (x >> 8) as f32 / (1u32 << 24) as f32
    };
    (next(), next(), next())
}

impl AmbientScene for Runes {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let mut lines = SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
        self.layout_into(&mut lines, frame.size(), t, palette, params);
        let glow = params.quality == Quality::High && params.intensity > 0.0;
        let paint = |frame: &mut Frame, line: &Line, width: f32, alpha: f32| {
            let points = line.points.as_slice();
            let path = Path::new(|b| {
                b.move_to(points[0]);
                for p in &points[1..] {
                    b.line_to(*p);
                }
            });
            let color = params.fade(Color {
                a: line.color.a * alpha * Self::strength_at(points[0].y),
                ..line.color
            });
            frame.stroke(
                &path,
                Stroke::default()
                    .with_width(width)
                    .with_color(color)
                    .with_line_cap(LineCap::Round),
            );
        };
        if glow {
            let halo = (0.18 * params.intensity).min(0.5);
            for line in &lines {
                paint(frame, line, line.width * 3.5, halo);
            }
        }
        for line in &lines {
            paint(frame, line, line.width, 1.0);
        }
        lines.clear();
        SCRATCH.with(|s| *s.borrow_mut() = lines);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const SIZE: Size = Size::new(1280.0, 800.0);

    fn colors(lines: &[Line]) -> Vec<Color> {
        lines.iter().map(|l| l.color).collect()
    }

    fn close(a: &[Color], b: &[Color]) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                (x.r - y.r).abs() < 1e-3
                    && (x.g - y.g).abs() < 1e-3
                    && (x.b - y.b).abs() < 1e-3
                    && (x.a - y.a).abs() < 1e-3
            })
    }

    #[test]
    fn colour_phase_repeats_after_one_cycle() {
        let palette = Palette::default();
        let mut values = BTreeMap::new();
        values.insert("cycle_s".to_owned(), 8.0);
        values.insert("rotation_speed".to_owned(), 0.0);
        let params = SceneParams::new(values, 1.0);
        let a = Runes.layout(SIZE, 3.0, &palette, &params);
        let b = Runes.layout(SIZE, 11.0, &palette, &params);
        assert!(close(&colors(&a), &colors(&b)));
        let c = Runes.layout(SIZE, 5.0, &palette, &params);
        assert!(!close(&colors(&a), &colors(&c)));
    }

    #[test]
    fn layout_into_reuses_the_buffer_and_matches_layout() {
        let palette = Palette::default();
        let params = SceneParams::default();
        let mut buf = Vec::new();
        Runes.layout_into(&mut buf, SIZE, 2.0, &palette, &params);
        let first = buf.len();
        Runes.layout_into(&mut buf, SIZE, 2.0, &palette, &params);
        assert_eq!(buf.len(), first);
        assert_eq!(buf, Runes.layout(SIZE, 2.0, &palette, &params));
    }

    #[test]
    fn high_quality_lines_are_inline_segments() {
        let palette = Palette::default();
        let lines = Runes.layout(SIZE, 1.0, &palette, &SceneParams::default());
        assert!(lines.iter().all(|l| matches!(l.points, Points::Segment(_))));
        let low = SceneParams::default().with_quality(Quality::Low);
        let lines = Runes.layout(SIZE, 1.0, &palette, &low);
        assert!(lines.iter().all(|l| l.points.as_slice().len() >= 2));
    }

    #[test]
    fn flow_color_wraps_and_hits_stops() {
        let palette = Palette::default();
        assert_eq!(Runes::flow_color(&palette, 0.0).r, palette.accent.r);
        let wrapped = Runes::flow_color(&palette, 1.25);
        let direct = Runes::flow_color(&palette, 0.25);
        assert!((wrapped.g - direct.g).abs() < 1e-5);
    }

    #[test]
    fn static_frame_is_the_time_zero_frame() {
        let palette = Palette::default();
        let params = SceneParams::default();
        let zero = Runes.layout(SIZE, 0.0, &palette, &params);
        assert_eq!(zero, Runes.layout(SIZE, 0.0, &palette, &params));
        assert!(!zero.is_empty());
    }

    #[test]
    fn low_quality_draws_far_fewer_lines() {
        let palette = Palette::default();
        let high = SceneParams::default();
        let low = high.with_quality(Quality::Low);
        let h = Runes.layout(SIZE, 1.0, &palette, &high).len();
        let l = Runes.layout(SIZE, 1.0, &palette, &low).len();
        assert!(l * 2 < h, "low {l} vs high {h}");
    }

    #[test]
    fn low_quality_uses_a_single_ring() {
        let palette = Palette::default();
        let low = SceneParams::default().with_quality(Quality::Low);
        assert!(Runes.layout(SIZE, 1.0, &palette, &low).len() < 100);
    }

    #[test]
    fn header_band_is_damped_below_body_strength() {
        let top = Runes::strength_at(0.0);
        let body = Runes::strength_at(HEADER_BAND * 2.0);
        assert!(top < body);
        assert!(body <= STROKE_STRENGTH + 1e-6);
    }

    #[test]
    fn rotation_is_seamless_at_the_time_wrap() {
        let wrap = SCENE_TIME_WRAP as f32;
        let a = Runes::rotation(0.04, 0.0).rem_euclid(TAU);
        let b = Runes::rotation(0.04, wrap).rem_euclid(TAU);
        assert!((a - b).abs() < 1e-3 || (a - b).abs() > TAU - 1e-3);
    }
}
