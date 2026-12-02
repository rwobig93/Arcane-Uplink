//! Runtime rendering of the tray icon with an unread-count badge.

use crate::platform::icon;
use crate::theme::Palette;

/// Sizes needed across Windows DPI scales (100% 16, 125% 20, 150% 24, 200% 32, 300% 48) and common
/// StatusNotifierItem host sizes.
#[cfg(test)]
const ICON_SIZES: [u32; 5] = [16, 20, 24, 32, 48];

const BADGE_TEXT: [u8; 3] = [0xFF, 0xFF, 0xFF];
const PAD: u32 = 2;

/// Pre-rendered glyph bitmaps, one string per row, `#` is lit.
struct Font {
    width: u32,
    height: u32,
    glyphs: &'static [(char, &'static [&'static str])],
}

const FONT_3X5: Font = Font {
    width: 3,
    height: 5,
    glyphs: &[
        ('0', &["###", "#.#", "#.#", "#.#", "###"]),
        ('1', &[".#.", "##.", ".#.", ".#.", "###"]),
        ('2', &["###", "..#", "###", "#..", "###"]),
        ('3', &["###", "..#", "###", "..#", "###"]),
        ('4', &["#.#", "#.#", "###", "..#", "..#"]),
        ('5', &["###", "#..", "###", "..#", "###"]),
        ('6', &["###", "#..", "###", "#.#", "###"]),
        ('7', &["###", "..#", "..#", "..#", "..#"]),
        ('8', &["###", "#.#", "###", "#.#", "###"]),
        ('9', &["###", "#.#", "###", "..#", "###"]),
        ('+', &["...", ".#.", "###", ".#.", "..."]),
    ],
};

const FONT_5X7: Font = Font {
    width: 5,
    height: 7,
    glyphs: &[
        (
            '0',
            &[
                ".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###.",
            ],
        ),
        (
            '1',
            &[
                "..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###.",
            ],
        ),
        (
            '2',
            &[
                ".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####",
            ],
        ),
        (
            '3',
            &[
                "####.", "....#", "....#", ".###.", "....#", "....#", "####.",
            ],
        ),
        (
            '4',
            &[
                "...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#.",
            ],
        ),
        (
            '5',
            &[
                "#####", "#....", "####.", "....#", "....#", "#...#", ".###.",
            ],
        ),
        (
            '6',
            &[
                "..##.", ".#...", "#....", "####.", "#...#", "#...#", ".###.",
            ],
        ),
        (
            '7',
            &[
                "#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#...",
            ],
        ),
        (
            '8',
            &[
                ".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###.",
            ],
        ),
        (
            '9',
            &[
                ".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##..",
            ],
        ),
        (
            '+',
            &[
                ".....", "..#..", "..#..", "#####", "..#..", "..#..", ".....",
            ],
        ),
    ],
};

/// A straight-alpha RGBA bitmap.
#[derive(Clone)]
pub struct Rgba {
    pub size: u32,
    pub pixels: Vec<u8>,
}

impl Rgba {
    fn new(size: u32) -> Self {
        Self {
            size,
            pixels: vec![0; (size * size * 4) as usize],
        }
    }

    /// Source-over blend of `color` at `coverage` (0..=1) into one pixel.
    fn blend(&mut self, x: u32, y: u32, color: [u8; 3], coverage: f32) {
        if x >= self.size || y >= self.size || coverage <= 0.0 {
            return;
        }
        let i = ((y * self.size + x) * 4) as usize;
        let src_a = coverage.clamp(0.0, 1.0);
        let dst_a = f32::from(self.pixels[i + 3]) / 255.0;
        let out_a = src_a + dst_a * (1.0 - src_a);
        for (c, src) in color.iter().enumerate() {
            let dst = f32::from(self.pixels[i + c]);
            let v = (f32::from(*src) * src_a + dst * dst_a * (1.0 - src_a)) / out_a;
            self.pixels[i + c] = v.round() as u8;
        }
        self.pixels[i + 3] = (out_a * 255.0).round() as u8;
    }

    /// Fills a rounded rectangle with 1px analytic edge anti-aliasing.
    fn fill_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: [u8; 3]) {
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        let (hx, hy) = (w / 2.0 - radius, h / 2.0 - radius);
        for py in 0..self.size {
            for px in 0..self.size {
                let dx = ((px as f32 + 0.5 - cx).abs() - hx).max(0.0);
                let dy = ((py as f32 + 0.5 - cy).abs() - hy).max(0.0);
                let dist = (dx * dx + dy * dy).sqrt() - radius;
                self.blend(px, py, color, 0.5 - dist);
            }
        }
    }
}

/// Text shown inside the badge: the count up to 9, then `9+`.
pub fn badge_label(count: u32) -> Option<&'static str> {
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    match count {
        0 => None,
        1..=9 => Some(DIGITS[count as usize]),
        _ => Some("9+"),
    }
}

/// Badge fill taken from the theme's danger colour.
pub fn badge_fill(palette: &Palette) -> [u8; 3] {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let c = palette.danger;
    [channel(c.r), channel(c.g), channel(c.b)]
}

/// Pixel rectangle `(x, y, w, h)` the badge occupies in an icon of `size`.
pub fn badge_bounds(size: u32, label: &str) -> (u32, u32, u32, u32) {
    let metrics = Metrics::for_size(size, label);
    let bx = size.saturating_sub(metrics.badge_w);
    let by = size.saturating_sub(metrics.badge_h);
    (bx, by, metrics.badge_w, metrics.badge_h)
}

/// The application icon without a badge: the bundled asset scaled to `size`, or a procedural
/// stand-in when the asset cannot be decoded.
pub fn base_icon(size: u32) -> Rgba {
    match icon::scaled(size) {
        Some(bundled) => Rgba {
            size,
            pixels: bundled.pixels,
        },
        None => procedural_icon(size),
    }
}

fn procedural_icon(size: u32) -> Rgba {
    let mut img = Rgba::new(size);
    draw_base(&mut img);
    img
}

/// Copy of `base` with the badge for `label` in the bottom-right corner, filled with the
/// palette's danger colour.
pub fn render_badged_icon(base: &Rgba, label: &str, palette: &Palette) -> Rgba {
    let mut img = base.clone();
    draw_badge(&mut img, label, badge_fill(palette));
    img
}

fn draw_base(img: &mut Rgba) {
    let s = img.size as f32;
    img.fill_round_rect(0.0, 0.0, s, s, s * 0.22, [0x14, 0x10, 0x2B]);
    img.fill_round_rect(
        s * 0.12,
        s * 0.12,
        s * 0.76,
        s * 0.76,
        s * 0.16,
        [0x00, 0xE5, 0xFF],
    );
    img.fill_round_rect(
        s * 0.24,
        s * 0.24,
        s * 0.52,
        s * 0.52,
        s * 0.10,
        [0x14, 0x10, 0x2B],
    );
    img.fill_round_rect(
        s * 0.38,
        s * 0.38,
        s * 0.24,
        s * 0.24,
        s * 0.05,
        [0xB4, 0x5C, 0xFF],
    );
}

struct Metrics {
    font: &'static Font,
    scale: u32,
    gap: u32,
    text_w: u32,
    text_h: u32,
    badge_w: u32,
    badge_h: u32,
}

impl Metrics {
    fn for_size(size: u32, label: &str) -> Self {
        let (font, scale) = match size {
            0..=23 => (&FONT_3X5, 1),
            24..=47 => (&FONT_5X7, 1),
            _ => (&FONT_5X7, 2),
        };
        let chars = label.chars().count().max(1) as u32;
        let gap = scale;
        let text_w = chars * font.width * scale + (chars - 1) * gap;
        let text_h = font.height * scale;
        let badge_h = text_h + PAD * 2 * scale;
        let badge_w = (text_w + PAD * 2 * scale).max(badge_h);
        Self {
            font,
            scale,
            gap,
            text_w,
            text_h,
            badge_w,
            badge_h,
        }
    }
}

fn draw_badge(img: &mut Rgba, label: &str, fill: [u8; 3]) {
    let m = Metrics::for_size(img.size, label);
    let (bx, by, badge_w, badge_h) = badge_bounds(img.size, label);
    let (font, scale) = (m.font, m.scale);

    img.fill_round_rect(
        bx as f32,
        by as f32,
        badge_w as f32,
        badge_h as f32,
        badge_h as f32 / 2.0,
        fill,
    );

    let tx = bx + (badge_w - m.text_w) / 2;
    let ty = by + (badge_h - m.text_h) / 2;
    for (n, ch) in label.chars().enumerate() {
        let Some((_, rows)) = font.glyphs.iter().find(|(c, _)| *c == ch) else {
            continue;
        };
        let gx = tx + n as u32 * (font.width * scale + m.gap);
        for (ry, row) in rows.iter().enumerate() {
            for (rx, cell) in row.bytes().enumerate() {
                if cell != b'#' {
                    continue;
                }
                for oy in 0..scale {
                    for ox in 0..scale {
                        img.blend(
                            gx + rx as u32 * scale + ox,
                            ty + ry as u32 * scale + oy,
                            BADGE_TEXT,
                            1.0,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_cap_at_nine_plus() {
        assert_eq!(badge_label(0), None);
        assert_eq!(badge_label(1), Some("1"));
        assert_eq!(badge_label(9), Some("9"));
        assert_eq!(badge_label(10), Some("9+"));
        assert_eq!(badge_label(250), Some("9+"));
    }

    #[test]
    fn badge_only_changes_pixels_inside_its_bounds() {
        let palette = Palette::default();
        for size in ICON_SIZES {
            let base = base_icon(size);
            for label in ["1", "9", "9+"] {
                let badged = render_badged_icon(&base, label, &palette);
                let (bx, by, bw, bh) = badge_bounds(size, label);
                let mut changed_inside = false;
                for y in 0..size {
                    for x in 0..size {
                        let i = ((y * size + x) * 4) as usize;
                        let differs = base.pixels[i..i + 4] != badged.pixels[i..i + 4];
                        let inside = x >= bx && x < bx + bw && y >= by && y < by + bh;
                        assert!(inside || !differs, "pixel {x},{y} changed outside badge");
                        changed_inside |= differs && inside;
                    }
                }
                assert!(changed_inside, "size {size} label {label}");
            }
        }
    }

    #[test]
    fn badge_uses_the_danger_colour() {
        let palette = Palette::default();
        let badged = render_badged_icon(&base_icon(32), "1", &palette);
        let fill = badge_fill(&palette);
        assert!(badged
            .pixels
            .chunks_exact(4)
            .any(|p| p[..3] == fill && p[3] == 255));
    }

    #[test]
    fn base_icon_comes_from_the_bundled_asset() {
        let base = base_icon(32);
        assert_eq!(base.pixels, icon::scaled(32).expect("bundled").pixels);
        assert_ne!(base.pixels, procedural_icon(32).pixels);
    }

    #[test]
    fn nine_plus_differs_from_nine() {
        let palette = Palette::default();
        let base = base_icon(32);
        assert_ne!(
            render_badged_icon(&base, "9", &palette).pixels,
            render_badged_icon(&base, "9+", &palette).pixels
        );
    }
}
