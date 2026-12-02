//! Glass theme scene: soft neon light pools drifting slowly behind the translucent panels, plus
//! a faint diagonal sheen, so frosted surfaces have something to diffuse.

use std::f32::consts::TAU;

use iced::widget::canvas::{gradient::Linear, Frame, Path};
use iced::{Color, Point, Size};

use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// Each pool is a stack of concentric discs whose alpha accumulates towards the centre, a cheap
/// stand-in for a radial falloff. Orbit periods divide the scene time wrap, so the loop never
/// jumps.
#[derive(Debug, Default)]
pub struct GlassScene;

#[derive(Clone, Copy)]
enum Tint {
    Glow,
    Glow2,
    Accent,
}

impl Tint {
    fn pick(self, palette: &Palette) -> Color {
        match self {
            Self::Glow => palette.glow,
            Self::Glow2 => palette.glow2,
            Self::Accent => palette.accent,
        }
    }
}

struct Pool {
    /// Orbit centre as a fraction of the window.
    anchor: (f32, f32),
    /// Orbit radii as a fraction of the window.
    orbit: (f32, f32),
    period: f32,
    phase: f32,
    /// Outer radius as a fraction of the window's longer side.
    radius: f32,
    /// Accumulated alpha at the centre before intensity.
    peak: f32,
    tint: Tint,
}

const POOLS: [Pool; 3] = [
    Pool {
        anchor: (0.18, 0.22),
        orbit: (0.06, 0.05),
        period: 120.0,
        phase: 0.0,
        radius: 0.42,
        peak: 0.11,
        tint: Tint::Glow,
    },
    Pool {
        anchor: (0.84, 0.78),
        orbit: (0.05, 0.07),
        period: 180.0,
        phase: 0.35,
        radius: 0.38,
        peak: 0.09,
        tint: Tint::Glow2,
    },
    Pool {
        anchor: (0.62, 0.12),
        orbit: (0.08, 0.04),
        period: 240.0,
        phase: 0.7,
        radius: 0.26,
        peak: 0.05,
        tint: Tint::Accent,
    },
];

/// Seconds for the sheen to sway once; divides the scene time wrap.
const SHEEN_PERIOD: f32 = 90.0;

impl GlassScene {
    pub const ID: &'static str = "glass";

    fn render(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        let gain = (params.intensity * params.get_clamped("strength", 1.0, 0.0, 2.0)).min(2.0);
        if gain <= 0.0 || size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let rings = if params.quality == Quality::Low { 3 } else { 6 };
        for pool in &POOLS {
            Self::pool(frame, size, t, pool, rings, gain, palette, params);
        }
        Self::sheen(frame, size, t, gain, palette, params);
    }

    fn pool(
        frame: &mut Frame,
        size: Size,
        t: f32,
        pool: &Pool,
        rings: u32,
        gain: f32,
        palette: &Palette,
        params: &SceneParams,
    ) {
        let angle = (t / pool.period + pool.phase).fract() * TAU;
        let centre = Point::new(
            size.width * (pool.anchor.0 + pool.orbit.0 * angle.cos()),
            size.height * (pool.anchor.1 + pool.orbit.1 * angle.sin()),
        );
        let outer = size.width.max(size.height) * pool.radius;
        let step = (pool.peak * gain / rings as f32).min(1.0);
        let tint = pool.tint.pick(palette);
        for ring in 0..rings {
            let radius = outer * (1.0 - ring as f32 / rings as f32);
            frame.fill(
                &Path::circle(centre, radius),
                params.fade(Color { a: step, ..tint }),
            );
        }
    }

    /// A wide diagonal band of light, brightest along its middle, like a reflection on glass.
    fn sheen(
        frame: &mut Frame,
        size: Size,
        t: f32,
        gain: f32,
        palette: &Palette,
        params: &SceneParams,
    ) {
        let sway = ((t / SHEEN_PERIOD).fract() * TAU).sin() * 0.04;
        let x = size.width * (0.34 + sway);
        let band = size.width.max(size.height) * 0.22;
        let lean = size.height * 0.45;
        let path = Path::new(|b| {
            b.move_to(Point::new(x + lean, 0.0));
            b.line_to(Point::new(x + lean + band, 0.0));
            b.line_to(Point::new(x + band - lean, size.height));
            b.line_to(Point::new(x - lean, size.height));
            b.close();
        });
        let light = |a: f32| {
            params.fade(Color {
                a: (a * gain).min(1.0),
                ..palette.text
            })
        };
        let across = Linear::new(Point::new(x, 0.0), Point::new(x + band, 0.0))
            .add_stop(0.0, light(0.0))
            .add_stop(0.5, light(0.035))
            .add_stop(1.0, light(0.0));
        frame.fill(&path, across);
    }
}

impl AmbientScene for GlassScene {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        self.render(frame, t, palette, params);
    }

    fn static_frame(&self, frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        self.render(frame, 0.0, palette, &params.with_quality(Quality::Low));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::scene::SCENE_TIME_WRAP;

    #[test]
    fn loops_divide_the_scene_time_wrap() {
        for period in POOLS.iter().map(|p| p.period).chain([SHEEN_PERIOD]) {
            let loops = SCENE_TIME_WRAP / f64::from(period);
            assert_eq!(loops.fract(), 0.0, "{period}");
        }
    }

    #[test]
    fn pools_stay_subtle() {
        for pool in &POOLS {
            assert!(
                pool.peak * 2.0 <= 0.25,
                "max intensity keeps the pool faint"
            );
        }
    }
}
