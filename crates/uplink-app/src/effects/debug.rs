//! Diagnostic scene for measuring the effects layer's frame cost.
//!
//! Not selectable by themes; enable it with `UPLINK_EFFECTS_SCENE=debug`.

use std::f32::consts::TAU;

use iced::widget::canvas::{Frame, Path, Stroke};
use iced::{Point, Vector};

use super::scene::{AmbientScene, SceneParams};
use super::tier::Quality;
use crate::theme::Palette;

/// Orbiting dots and a sweeping line: cheap, obviously moving and quality-aware.
#[derive(Debug, Default, Clone, Copy)]
pub struct DebugScene;

impl DebugScene {
    pub const ID: &'static str = "debug";
    /// Seconds per revolution; divides the scene time wrap.
    const PERIOD: f32 = 12.0;

    fn dot_count(quality: Quality) -> usize {
        match quality {
            Quality::Low => 16,
            Quality::High => 48,
        }
    }
}

impl AmbientScene for DebugScene {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let center = frame.center();
        let radius = frame.width().min(frame.height()) * 0.35;
        let phase = t / Self::PERIOD * TAU;
        let count = Self::dot_count(params.quality);

        for i in 0..count {
            let offset = i as f32 / count as f32 * TAU;
            let angle = phase + offset;
            let wobble = 1.0 + 0.08 * (phase * 3.0 + offset * 2.0).sin();
            let at = center + Vector::new(angle.cos(), angle.sin()) * (radius * wobble);
            let color = if i % 2 == 0 {
                palette.accent
            } else {
                palette.accent2
            };
            frame.fill(
                &Path::circle(at, 3.0),
                params.fade(iced::Color { a: 0.55, ..color }),
            );
        }

        let sweep = Point::new(
            center.x + phase.cos() * radius * 1.2,
            center.y + phase.sin() * radius * 1.2,
        );
        frame.stroke(
            &Path::line(center, sweep),
            Stroke::default()
                .with_width(1.5)
                .with_color(params.fade(iced::Color {
                    a: 0.35,
                    ..palette.glow
                })),
        );
    }
}
