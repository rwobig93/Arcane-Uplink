//! Dragonfire theme scene: small warm embers rising over a faint glow along the bottom edge.

use std::f32::consts::TAU;

use iced::widget::canvas::Frame;
use iced::widget::canvas::Path;
use iced::{Color, Point, Size};

use super::code_rain::hash01;
use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// Embers rise from below the bottom edge to above the top, swaying as they go. Each ember's
/// position is a pure function of its index and the scene time; periods divide the scene time
/// wrap, so the loop never jumps.
#[derive(Debug, Default)]
pub struct Embers;

/// Seconds an ember needs to cross the window; each divides 3600.
const PERIODS: [f32; 8] = [8.0, 9.0, 10.0, 12.0, 15.0, 18.0, 20.0, 24.0];
const BASE_HIGH: f32 = 40.0;
const BASE_LOW: f32 = 18.0;
/// Large soft discs along the bottom edge that breathe slowly; each divides 3600.
const GLOW_PERIODS: [f32; 3] = [30.0, 45.0, 60.0];

impl Embers {
    pub const ID: &'static str = "embers";

    /// Number of embers drawn for a quality tier and density multiplier.
    fn count(quality: Quality, density: f32) -> u32 {
        let base = if quality == Quality::Low {
            BASE_LOW
        } else {
            BASE_HIGH
        };
        (base * density).round() as u32
    }

    /// Position and life (0..1 along the rise) of ember `i` at time `t`.
    fn ember_at(i: u32, t: f32, size: Size) -> (Point, f32) {
        let period = PERIODS[(hash01(i, 1) * PERIODS.len() as f32) as usize % PERIODS.len()];
        let life = (t / period + hash01(i, 2)).fract();
        let sway = size.width * (0.01 + hash01(i, 3) * 0.03);
        let turns = 1.0 + (hash01(i, 4) * 3.0).floor();
        let x = hash01(i, 5) * size.width + (life * TAU * turns + hash01(i, 6) * TAU).sin() * sway;
        let y = size.height * (1.04 - life * 1.1);
        (Point::new(x, y), life)
    }

    fn render(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let low = params.quality == Quality::Low;
        let density = params.get_clamped("density", 1.0, 0.2, 2.0);
        let gain = (params.intensity * 0.9).clamp(0.0, 2.0);
        let longer = size.width.max(size.height);

        let glows = if low { 2 } else { 3 };
        for g in 0..glows {
            let period = GLOW_PERIODS[g as usize % GLOW_PERIODS.len()];
            let breath = 0.65 + 0.35 * ((t / period + hash01(g, 20)) * TAU).sin();
            let radius = longer * (0.16 + hash01(g, 21) * 0.08);
            let at = Point::new(
                size.width * (0.2 + 0.3 * g as f32 + hash01(g, 22) * 0.1),
                size.height + radius * 0.35,
            );
            let tint = if g % 2 == 0 {
                palette.glow
            } else {
                palette.accent2
            };
            frame.fill(
                &Path::circle(at, radius),
                params.fade(Color {
                    a: (0.03 * breath * gain).min(1.0),
                    ..tint
                }),
            );
        }

        let tints = [palette.accent, palette.glow, palette.accent2];
        for i in 0..Self::count(params.quality, density) {
            let (at, life) = Self::ember_at(i, t, size);
            let fade = (life / 0.12).min(1.0) * ((1.0 - life) / 0.4).min(1.0);
            let flicker = 0.8 + 0.2 * (life * TAU * (3.0 + (hash01(i, 7) * 4.0).floor())).sin();
            let alpha = fade * fade * flicker * gain;
            if alpha <= 0.004 {
                continue;
            }
            let tint = tints[(hash01(i, 8) * tints.len() as f32) as usize % tints.len()];
            let radius = 0.8 + hash01(i, 9) * 1.4;
            let color = |a: f32| {
                params.fade(Color {
                    a: (a * alpha).min(1.0),
                    ..tint
                })
            };

            if !low {
                frame.fill(&Path::circle(at, radius * 3.2), color(0.12));
            }
            frame.fill(&Path::circle(at, radius), color(0.7));
        }
    }
}

impl AmbientScene for Embers {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        self.render(frame, t, palette, params);
    }

    fn static_frame(&self, frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        self.render(frame, 5.0, palette, &params.with_quality(Quality::Low));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::scene::SCENE_TIME_WRAP;

    #[test]
    fn loops_divide_the_scene_time_wrap() {
        for period in PERIODS.into_iter().chain(GLOW_PERIODS) {
            let loops = SCENE_TIME_WRAP / f64::from(period);
            assert_eq!(loops.fract(), 0.0, "{period}");
        }
    }

    #[test]
    fn positions_are_deterministic_and_loop() {
        let size = Size::new(800.0, 600.0);
        for i in 0..BASE_HIGH as u32 {
            let (a, la) = Embers::ember_at(i, 12.5, size);
            let (b, lb) = Embers::ember_at(i, 12.5, size);
            assert_eq!((a, la), (b, lb));
            let (c, _) = Embers::ember_at(i, 12.5 + 3600.0, size);
            assert!((a.x - c.x).abs() < 0.5 && (a.y - c.y).abs() < 0.5, "{i}");
        }
    }

    #[test]
    fn count_scales_with_quality_and_density() {
        assert_eq!(Embers::count(Quality::High, 1.0), 40);
        assert_eq!(Embers::count(Quality::Low, 1.0), 18);
        assert!(Embers::count(Quality::High, 2.0) > Embers::count(Quality::High, 1.0));
        assert!(Embers::count(Quality::High, 0.2) < Embers::count(Quality::High, 1.0));
    }
}
