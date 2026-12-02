//! Bubblegum theme scene: soft neon bubbles drifting upward.

use std::f32::consts::TAU;

use iced::widget::canvas::{Frame, Path, Stroke};
use iced::{Color, Point};

use super::code_rain::hash01;
use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// Translucent bubbles with a rim and a highlight. Rise and sway periods divide
/// the scene time wrap, so the loop never jumps.
#[derive(Debug, Default)]
pub struct Bubbles;

/// Seconds for a bubble to cross the window; each divides 3600.
const RISE: [f32; 6] = [20.0, 24.0, 30.0, 36.0, 40.0, 45.0];
const SWAY: [f32; 4] = [12.0, 15.0, 18.0, 20.0];

impl Bubbles {
    pub const ID: &'static str = "bubbles";

    fn render(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        let low = params.quality == Quality::Low;
        let density = params.get_clamped("density", 1.0, 0.2, 2.0);
        let count = ((if low { 8.0 } else { 16.0 }) * density).round() as u32;
        let gain = (params.intensity * 0.8).clamp(0.0, 2.0);
        let scale = (size.width.min(size.height) / 700.0).clamp(0.6, 1.6);
        let tints = [palette.accent, palette.accent2, palette.info];

        for i in 0..count {
            let radius = (14.0 + hash01(i, 1) * 44.0) * scale;
            let rise = RISE[(hash01(i, 2) * RISE.len() as f32) as usize % RISE.len()];
            let sway = SWAY[(hash01(i, 3) * SWAY.len() as f32) as usize % SWAY.len()];
            let phase = (t / rise + hash01(i, 4)).fract();
            let travel = size.height + radius * 2.0;
            let y = size.height + radius - phase * travel;
            let drift = (t / sway + hash01(i, 5)).fract() * TAU;
            let x = hash01(i, 6) * size.width + drift.sin() * 22.0 * scale;
            let tint = tints[(hash01(i, 7) * 3.0) as usize % 3];
            let at = Point::new(x, y);
            let color = |a: f32| {
                params.fade(Color {
                    a: (a * gain).min(1.0),
                    ..tint
                })
            };

            frame.fill(&Path::circle(at, radius), color(0.07));
            if !low {
                frame.fill(&Path::circle(at, radius * 1.35), color(0.025));
            }
            frame.stroke(
                &Path::circle(at, radius),
                Stroke::default().with_width(1.5).with_color(color(0.4)),
            );
            frame.fill(
                &Path::circle(
                    Point::new(at.x - radius * 0.35, at.y - radius * 0.35),
                    radius * 0.14,
                ),
                params.fade(Color {
                    a: (0.45 * gain).min(1.0),
                    ..palette.text
                }),
            );
        }
    }
}

impl AmbientScene for Bubbles {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        self.render(frame, t, palette, params);
    }

    fn static_frame(&self, frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        self.render(frame, 7.0, palette, &params.with_quality(Quality::Low));
    }
}
