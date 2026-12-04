//! Glass theme scene: a few slow gradient ribbons in the theme's glow colours, so the frosted
//! panels have soft colour to diffuse.

use std::f32::consts::TAU;

use iced::widget::canvas::{gradient::Linear, Frame, Path};
use iced::{Color, Point};

use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// Each ribbon is a band whose centre line follows a travelling sine wave and fades to nothing at
/// both edges. Wave periods divide the scene time wrap, so the loop never jumps.
#[derive(Debug, Default)]
pub struct Aurora;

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

struct Ribbon {
    /// Vertical centre as a fraction of the window height.
    centre: f32,
    /// Wave amplitude as a fraction of the window height.
    amplitude: f32,
    /// Band thickness as a fraction of the window height.
    thickness: f32,
    /// Wave cycles across the window width.
    cycles: f32,
    /// Seconds for the wave to travel one full cycle.
    period: f32,
    phase: f32,
    /// Alpha at the middle of the band before intensity.
    peak: f32,
    tint: Tint,
}

/// The ribbon periods are long, so Default runs scene time faster than wall time.
const PACE: f32 = 4.0;

const RIBBONS: [Ribbon; 3] = [
    Ribbon {
        centre: 0.30,
        amplitude: 0.08,
        thickness: 0.30,
        cycles: 1.2,
        period: 120.0,
        phase: 0.0,
        peak: 0.10,
        tint: Tint::Glow,
    },
    Ribbon {
        centre: 0.58,
        amplitude: 0.10,
        thickness: 0.34,
        cycles: 0.9,
        period: 180.0,
        phase: 0.4,
        peak: 0.08,
        tint: Tint::Glow2,
    },
    Ribbon {
        centre: 0.82,
        amplitude: 0.06,
        thickness: 0.24,
        cycles: 1.6,
        period: 90.0,
        phase: 0.75,
        peak: 0.05,
        tint: Tint::Accent,
    },
];

impl Aurora {
    pub const ID: &'static str = "aurora";

    fn render(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        let gain = (params.intensity * params.get_clamped("strength", 1.0, 0.0, 2.0)).min(2.0);
        if gain <= 0.0 || size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let steps: u32 = if params.quality == Quality::Low {
            24
        } else {
            48
        };
        for ribbon in &RIBBONS {
            let angle = (t / ribbon.period + ribbon.phase).fract() * TAU;
            let centre = size.height * ribbon.centre;
            let amplitude = size.height * ribbon.amplitude;
            let half = size.height * ribbon.thickness * 0.5;
            let wave =
                |x: f32| centre + amplitude * (x / size.width * ribbon.cycles * TAU + angle).sin();
            let path = Path::new(|b| {
                for i in 0..=steps {
                    let x = size.width * i as f32 / steps as f32;
                    let p = Point::new(x, wave(x) - half);
                    if i == 0 {
                        b.move_to(p);
                    } else {
                        b.line_to(p);
                    }
                }
                for i in (0..=steps).rev() {
                    let x = size.width * i as f32 / steps as f32;
                    b.line_to(Point::new(x, wave(x) + half));
                }
                b.close();
            });
            let tint = ribbon.tint.pick(palette);
            let color = |a: f32| {
                params.fade(Color {
                    a: (a * gain).min(1.0),
                    ..tint
                })
            };
            let top = centre - amplitude - half;
            let bottom = centre + amplitude + half;
            let across = Linear::new(Point::new(0.0, top), Point::new(0.0, bottom))
                .add_stop(0.0, color(0.0))
                .add_stop(0.5, color(ribbon.peak))
                .add_stop(1.0, color(0.0));
            frame.fill(&path, across);
        }
    }
}

impl AmbientScene for Aurora {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn pace(&self) -> f32 {
        PACE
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
        for ribbon in &RIBBONS {
            let loops = SCENE_TIME_WRAP / f64::from(ribbon.period);
            assert_eq!(loops.fract(), 0.0, "{}", ribbon.period);
        }
    }

    #[test]
    fn ribbons_stay_subtle() {
        for ribbon in &RIBBONS {
            assert!(
                ribbon.peak * 2.0 <= 0.25,
                "max intensity keeps the ribbon faint"
            );
        }
    }
}
