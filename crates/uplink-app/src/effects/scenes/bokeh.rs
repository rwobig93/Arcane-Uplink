//! Haze theme scene: large, faint out-of-focus discs drifting slowly.

use std::f32::consts::TAU;

use iced::widget::canvas::{Frame, Path, Stroke};
use iced::{Color, Point};

use super::code_rain::hash01;
use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// Soft discs that wander on small orbits around fixed anchors. Drift periods divide the scene
/// time wrap, so the loop never jumps.
#[derive(Debug, Default)]
pub struct Bokeh;

/// The drift periods are long, so Default runs scene time faster than wall time.
const PACE: f32 = 3.0;

/// Seconds for a disc to complete one drift orbit; each divides 3600.
const DRIFT: [f32; 5] = [60.0, 90.0, 120.0, 150.0, 180.0];

impl Bokeh {
    pub const ID: &'static str = "bokeh";

    fn render(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let low = params.quality == Quality::Low;
        let density = params.get_clamped("density", 1.0, 0.2, 2.0);
        let count = ((if low { 12.0 } else { 20.0 }) * density).round() as u32;
        let gain = (params.intensity * 0.8).clamp(0.0, 2.0);
        let longer = size.width.max(size.height);
        let tints = [palette.accent, palette.accent2, palette.glow, palette.glow2];

        for i in 0..count {
            let radius = longer * (0.05 + hash01(i, 1) * 0.09);
            let period = DRIFT[(hash01(i, 2) * DRIFT.len() as f32) as usize % DRIFT.len()];
            let angle = (t / period + hash01(i, 3)).fract() * TAU;
            let orbit = longer * (0.01 + hash01(i, 4) * 0.03);
            let at = Point::new(
                hash01(i, 5) * size.width + angle.cos() * orbit,
                hash01(i, 6) * size.height + angle.sin() * orbit,
            );
            let tint = tints[(hash01(i, 7) * tints.len() as f32) as usize % tints.len()];
            let color = |a: f32| {
                params.fade(Color {
                    a: (a * gain).min(1.0),
                    ..tint
                })
            };

            frame.fill(&Path::circle(at, radius), color(0.045));
            if !low {
                frame.stroke(
                    &Path::circle(at, radius),
                    Stroke::default().with_width(1.0).with_color(color(0.08)),
                );
            }
        }
    }
}

impl AmbientScene for Bokeh {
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
        self.render(frame, 7.0, palette, &params.with_quality(Quality::Low));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::scene::SCENE_TIME_WRAP;

    #[test]
    fn loops_divide_the_scene_time_wrap() {
        for period in DRIFT {
            let loops = SCENE_TIME_WRAP / f64::from(period);
            assert_eq!(loops.fract(), 0.0, "{period}");
        }
    }
}
