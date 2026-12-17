//! Tron theme scene: perspective grid lines slowly moving toward the viewer.

use iced::widget::canvas::{Frame, Path, Stroke};
use iced::{Color, Point};

use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// A floor grid receding to a glowing horizon. Rows advance with depth so they
/// bunch up near the horizon; the loop period divides the scene time wrap.
/// Rails and the horizon never move, so they form the cached static layer.
#[derive(Debug, Default)]
pub struct Grid;

/// Seconds for rows to advance one full row spacing.
const PERIOD: f32 = 6.0;
const HORIZON: f32 = 0.40;

impl Grid {
    pub const ID: &'static str = "grid";

    fn gain(params: &SceneParams) -> f32 {
        (params.intensity * 0.8).clamp(0.0, 2.0)
    }

    /// Rows advancing toward the viewer; the only part that depends on `t`.
    fn draw_rows(frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        let low = params.quality == Quality::Low;
        let density = params.get_clamped("density", 1.0, 0.4, 2.0);
        let gain = Self::gain(params);
        let horizon_y = size.height * HORIZON;
        let depth = size.height - horizon_y;

        let rows = ((if low { 9.0 } else { 14.0 }) * density).round().max(3.0) as u32;
        let advance = (t / PERIOD).fract();

        for i in 0..rows {
            let d = (i as f32 + advance) / rows as f32;
            let y = horizon_y + depth * d * d;
            let alpha = (0.1 + 0.5 * d) * gain;
            frame.stroke(
                &Path::line(Point::new(0.0, y), Point::new(size.width, y)),
                Stroke::default()
                    .with_width(if low { 1.0 } else { 1.0 + d })
                    .with_color(params.fade(Color {
                        a: alpha.min(1.0),
                        ..palette.accent
                    })),
            );
        }
    }

    /// Rails, horizon line and horizon glow: identical in every frame.
    fn draw_fixed(frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        let low = params.quality == Quality::Low;
        let density = params.get_clamped("density", 1.0, 0.4, 2.0);
        let gain = Self::gain(params);
        let horizon_y = size.height * HORIZON;
        let center_x = size.width * 0.5;
        let rail_count = ((if low { 12.0 } else { 20.0 }) * density).round().max(4.0) as i32;

        let spread = size.width * 1.6 / rail_count as f32;
        let rails = Path::new(|b| {
            for i in -rail_count..=rail_count {
                let bottom = center_x + i as f32 * spread;
                b.move_to(Point::new(center_x + (bottom - center_x) * 0.04, horizon_y));
                b.line_to(Point::new(bottom, size.height));
            }
        });
        frame.stroke(
            &rails,
            Stroke::default()
                .with_width(1.0)
                .with_color(params.fade(Color {
                    a: (0.22 * gain).min(1.0),
                    ..palette.accent
                })),
        );

        frame.stroke(
            &Path::line(
                Point::new(0.0, horizon_y),
                Point::new(size.width, horizon_y),
            ),
            Stroke::default()
                .with_width(2.0)
                .with_color(params.fade(Color {
                    a: (0.55 * gain).min(1.0),
                    ..palette.accent2
                })),
        );
        if !low {
            frame.stroke(
                &Path::line(
                    Point::new(0.0, horizon_y - 3.0),
                    Point::new(size.width, horizon_y - 3.0),
                ),
                Stroke::default()
                    .with_width(4.0)
                    .with_color(params.fade(Color {
                        a: (0.12 * gain).min(1.0),
                        ..palette.accent2
                    })),
            );
        }
    }
}

impl AmbientScene for Grid {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn has_static_layer(&self) -> bool {
        true
    }

    fn draw_static(&self, frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        Self::draw_fixed(frame, palette, params);
    }

    fn draw(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        Self::draw_rows(frame, t, palette, params);
    }

    fn static_frame(&self, frame: &mut Frame, palette: &Palette, params: &SceneParams) {
        let low = params.with_quality(Quality::Low);
        Self::draw_fixed(frame, palette, &low);
        Self::draw_rows(frame, 0.0, palette, &low);
    }
}
