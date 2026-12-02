//! Hacker theme scene: sparse falling glyph columns at low opacity.

use iced::widget::canvas::Frame;
use iced::{Color, Point, Size};

use crate::effects::scene::{AmbientScene, SceneParams};
use crate::effects::tier::Quality;
use crate::theme::Palette;

/// Falling columns of pseudo-glyphs: each cell is a few small bars chosen by a
/// hash, so no text shaping happens per frame. Column periods divide the scene
/// time wrap, so the loop never jumps.
#[derive(Debug, Default)]
pub struct CodeRain;

/// Seconds a column head needs to cross the window; each divides 3600.
const PERIODS: [f32; 8] = [9.0, 10.0, 12.0, 15.0, 16.0, 18.0, 20.0, 24.0];
const CELL_W: f32 = 16.0;
const CELL_H: f32 = 20.0;

/// Deterministic value in `0..1` from a seed and a salt.
pub(super) fn hash01(seed: u32, salt: u32) -> f32 {
    let mut x = seed
        .wrapping_mul(0x9E37_79B1)
        .wrapping_add(salt.wrapping_mul(0x85EB_CA6B))
        .wrapping_add(0x27D4_EB2F);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

impl CodeRain {
    pub const ID: &'static str = "code_rain";

    fn render(&self, frame: &mut Frame, t: f32, palette: &Palette, params: &SceneParams) {
        let size = frame.size();
        let low = params.quality == Quality::Low;
        let rows = (size.height / CELL_H).ceil().max(1.0);
        let columns = (size.width / CELL_W).floor() as u32;
        let density = params.get_clamped("density", 0.22, 0.0, 1.0) * if low { 0.6 } else { 1.0 };
        let trail = params.get_clamped("trail", 12.0, 3.0, 24.0) as u32;
        let trail = if low { trail.min(7) } else { trail };
        let gain = (params.intensity * 0.6).clamp(0.0, 1.6);
        let span = rows + trail as f32;

        for column in 0..columns {
            if hash01(column, 1) >= density {
                continue;
            }
            let pick = (hash01(column, 2) * PERIODS.len() as f32) as usize % PERIODS.len();
            let period = PERIODS[pick];
            let phase = (t / period + hash01(column, 3)).fract();
            let head = phase * span;
            let x = column as f32 * CELL_W;
            let hue = if hash01(column, 4) < 0.25 {
                palette.accent2
            } else {
                palette.accent
            };

            for k in 0..=trail {
                let row = (head - k as f32).floor();
                if row < 0.0 || row >= rows {
                    continue;
                }
                let fade = 1.0 - k as f32 / (trail + 1) as f32;
                let (color, alpha) = if k == 0 {
                    (palette.text, 0.55)
                } else {
                    (hue, 0.32 * fade * fade)
                };
                let glyph_seed = (column << 8) ^ (row as u32) ^ ((t * 2.0) as u32).wrapping_mul(31);
                draw_glyph(
                    frame,
                    Point::new(x + 2.0, row * CELL_H + 3.0),
                    glyph_seed,
                    params.fade(Color {
                        a: (alpha * gain).min(1.0),
                        ..color
                    }),
                    low,
                );
            }
        }
    }
}

/// A 3x3 grid of bars where the hash picks which ones are lit.
fn draw_glyph(frame: &mut Frame, origin: Point, seed: u32, color: Color, low: bool) {
    let bar = Size::new(3.0, 3.0);
    let bits = (hash01(seed, 9) * 512.0) as u32;
    let stride_x = 4.5;
    let stride_y = 5.5;
    let limit = if low { 6 } else { 9 };
    for cell in 0..limit {
        if bits & (1 << cell) != 0 {
            let at = Point::new(
                origin.x + (cell % 3) as f32 * stride_x,
                origin.y + (cell / 3) as f32 * stride_y,
            );
            frame.fill_rectangle(at, bar, color);
        }
    }
}

impl AmbientScene for CodeRain {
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
