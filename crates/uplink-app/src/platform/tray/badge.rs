//! Runtime rendering of the tray icon with an unread-count badge.

use crate::config::TrayBadgeColours;
use crate::platform::icon;
use crate::theme::glass::contrast_ratio;
use crate::theme::Palette;

/// Sizes needed across Windows DPI scales (100% 16, 125% 20, 150% 24, 200% 32, 300% 48) and common
/// StatusNotifierItem host sizes.
#[cfg(test)]
const ICON_SIZES: [u32; 6] = [16, 20, 22, 24, 32, 48];

const TEXT_LIGHT: [u8; 3] = [0xFF, 0xFF, 0xFF];
const TEXT_DARK: [u8; 3] = [0x11, 0x11, 0x11];
/// Fixed badge red; 5.6:1 against white digits.
const HIGH_CONTRAST_FILL: [u8; 3] = [0xC6, 0x28, 0x28];

/// Pre-rendered glyph bitmaps, one string per row, `#` is lit.
struct Font {
    width: u32,
    height: u32,
    glyphs: &'static [(char, &'static [&'static str])],
}

/// Bold two-pixel-stroke digits for slots of 24 px and up.
const FONT_6X9: Font = Font {
    width: 6,
    height: 9,
    glyphs: &[
        (
            '0',
            &[
                ".####.", "##..##", "##..##", "##..##", "##..##", "##..##", "##..##", "##..##",
                ".####.",
            ],
        ),
        (
            '1',
            &[
                "..##..", ".###..", "####..", "..##..", "..##..", "..##..", "..##..", "..##..",
                "######",
            ],
        ),
        (
            '2',
            &[
                ".####.", "##..##", "....##", "....##", "..###.", ".##...", "##....", "##....",
                "######",
            ],
        ),
        (
            '3',
            &[
                ".####.", "##..##", "....##", "..###.", "....##", "....##", "....##", "##..##",
                ".####.",
            ],
        ),
        (
            '4',
            &[
                "...###", "..####", ".##.##", "##..##", "##..##", "######", "....##", "....##",
                "....##",
            ],
        ),
        (
            '5',
            &[
                "######", "##....", "##....", "#####.", "....##", "....##", "....##", "##..##",
                ".####.",
            ],
        ),
        (
            '6',
            &[
                ".####.", "##..##", "##....", "#####.", "##..##", "##..##", "##..##", "##..##",
                ".####.",
            ],
        ),
        (
            '7',
            &[
                "######", "....##", "....##", "...##.", "...##.", "..##..", "..##..", "..##..",
                "..##..",
            ],
        ),
        (
            '8',
            &[
                ".####.", "##..##", "##..##", ".####.", "##..##", "##..##", "##..##", "##..##",
                ".####.",
            ],
        ),
        (
            '9',
            &[
                ".####.", "##..##", "##..##", "##..##", ".#####", "....##", "....##", "##..##",
                ".####.",
            ],
        ),
        (
            '+',
            &[
                "......", "......", "..##..", "..##..", "######", "..##..", "..##..", "......",
                "......",
            ],
        ),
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

/// Ring colour separating the badge from the icon, taken from the theme's background.
pub fn badge_ring(palette: &Palette) -> [u8; 3] {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let c = palette.base;
    [channel(c.r), channel(c.g), channel(c.b)]
}

/// Digit colour with the higher contrast against `fill`: white or near-black.
pub fn badge_text(fill: [u8; 3]) -> [u8; 3] {
    if text_contrast(TEXT_LIGHT, fill) >= text_contrast(TEXT_DARK, fill) {
        TEXT_LIGHT
    } else {
        TEXT_DARK
    }
}

/// WCAG contrast ratio between two opaque 8-bit colours.
fn text_contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let color = |c: [u8; 3]| iced::Color::from_rgb8(c[0], c[1], c[2]);
    contrast_ratio(color(a), color(b))
}

/// Colours of the unread badge: pill fill, separating ring and digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadgeStyle {
    pub fill: [u8; 3],
    pub ring: [u8; 3],
    pub text: [u8; 3],
}

impl BadgeStyle {
    /// Theme danger pill ringed in the theme background, with digits chosen for contrast.
    pub fn from_palette(palette: &Palette) -> Self {
        let fill = badge_fill(palette);
        Self {
            fill,
            ring: badge_ring(palette),
            text: badge_text(fill),
        }
    }

    /// Fixed red pill with white digits and a white halo, independent of the theme.
    pub fn high_contrast() -> Self {
        Self {
            fill: HIGH_CONTRAST_FILL,
            ring: TEXT_LIGHT,
            text: TEXT_LIGHT,
        }
    }

    /// Style for the user's badge colour setting.
    pub fn for_setting(colours: TrayBadgeColours, palette: &Palette) -> Self {
        match colours {
            TrayBadgeColours::Theme => Self::from_palette(palette),
            TrayBadgeColours::HighContrast => Self::high_contrast(),
        }
    }
}

/// Pixel rectangle `(x, y, w, h)` the badge, including its ring, occupies in an icon of `size`.
pub fn badge_bounds(size: u32, label: &str) -> (u32, u32, u32, u32) {
    let metrics = Metrics::for_size(size, label);
    let bx = size.saturating_sub(metrics.badge_w);
    let by = size.saturating_sub(metrics.badge_h);
    (bx, by, metrics.badge_w, metrics.badge_h)
}

/// The application icon without a badge: the bundled artwork filling a `size` slot, or a
/// procedural stand-in when the asset cannot be decoded.
pub fn base_icon(size: u32) -> Rgba {
    match icon::fitted(size) {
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

/// Copy of `base` with the badge for `label` in the bottom-right corner, drawn in `style`.
pub fn render_badged_icon(base: &Rgba, label: &str, style: &BadgeStyle) -> Rgba {
    let mut img = base.clone();
    draw_badge(&mut img, label, style);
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

/// Layout of a badge: fonts, padding and the resulting pixel sizes, all in whole pixels.
struct Metrics<'a> {
    font: &'static Font,
    scale: u32,
    gap: u32,
    ring: u32,
    text: &'a str,
    text_w: u32,
    text_h: u32,
    badge_w: u32,
    badge_h: u32,
}

impl<'a> Metrics<'a> {
    /// Slots of 20 px and below cannot fit `9+` legibly and show a bare `+`.
    fn drawn_text(size: u32, label: &'a str) -> &'a str {
        if size <= 20 && label == "9+" {
            "+"
        } else {
            label
        }
    }

    fn for_size(size: u32, label: &'a str) -> Self {
        // (font, scale, horizontal padding, vertical padding, ring width)
        let (font, scale, pad_x, pad_y, ring) = match size {
            0..=19 => (&FONT_5X7, 1, 2, 1, 1),
            20..=23 => (&FONT_5X7, 1, 2, 2, 1),
            24..=31 => (&FONT_6X9, 1, 2, 2, 1),
            32..=47 => (&FONT_6X9, 1, 3, 3, 1),
            _ => {
                let s = size / 24;
                (&FONT_6X9, s, 2 * s, 3 * s, s)
            }
        };
        let text = Self::drawn_text(size, label);
        let chars = text.chars().count().max(1) as u32;
        let gap = scale;
        let text_w = chars * font.width * scale + (chars - 1) * gap;
        let text_h = font.height * scale;
        let fill_h = text_h + pad_y * 2;
        let fill_w = (text_w + pad_x * 2).max(fill_h);
        Self {
            font,
            scale,
            gap,
            ring,
            text,
            text_w,
            text_h,
            badge_w: fill_w + ring * 2,
            badge_h: fill_h + ring * 2,
        }
    }
}

fn draw_badge(img: &mut Rgba, label: &str, style: &BadgeStyle) {
    let m = Metrics::for_size(img.size, label);
    let (bx, by, badge_w, badge_h) = badge_bounds(img.size, label);
    let (font, scale) = (m.font, m.scale);

    img.fill_round_rect(
        bx as f32,
        by as f32,
        badge_w as f32,
        badge_h as f32,
        badge_h as f32 / 2.0,
        style.ring,
    );
    let ring = m.ring as f32;
    img.fill_round_rect(
        bx as f32 + ring,
        by as f32 + ring,
        badge_w as f32 - ring * 2.0,
        badge_h as f32 - ring * 2.0,
        (badge_h as f32 - ring * 2.0) / 2.0,
        style.fill,
    );

    let tx = bx + (badge_w - m.text_w) / 2;
    let ty = by + (badge_h - m.text_h) / 2;
    for (n, ch) in m.text.chars().enumerate() {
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
                            style.text,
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
        let style = BadgeStyle::from_palette(&Palette::default());
        for size in ICON_SIZES {
            let base = base_icon(size);
            for label in ["1", "9", "9+"] {
                let badged = render_badged_icon(&base, label, &style);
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
        let style = BadgeStyle::from_palette(&Palette::default());
        let badged = render_badged_icon(&base_icon(32), "1", &style);
        let fill = style.fill;
        assert!(badged
            .pixels
            .chunks_exact(4)
            .any(|p| p[..3] == fill && p[3] == 255));
    }

    #[test]
    fn base_icon_comes_from_the_bundled_asset() {
        let base = base_icon(32);
        assert_eq!(base.pixels, icon::fitted(32).expect("bundled").pixels);
        assert_ne!(base.pixels, procedural_icon(32).pixels);
    }

    #[test]
    fn nine_plus_differs_from_nine() {
        let style = BadgeStyle::from_palette(&Palette::default());
        let base = base_icon(32);
        assert_ne!(
            render_badged_icon(&base, "9", &style).pixels,
            render_badged_icon(&base, "9+", &style).pixels
        );
    }

    #[test]
    fn badge_fits_inside_the_icon_for_every_count() {
        for size in ICON_SIZES {
            for count in 1..=12 {
                let label = badge_label(count).expect("label");
                let m = Metrics::for_size(size, label);
                assert!(
                    m.badge_w <= size && m.badge_h <= size,
                    "size {size} {label}"
                );
                let (bx, by, bw, bh) = badge_bounds(size, label);
                assert_eq!((bx + bw, by + bh), (size, size));
                assert!(
                    m.text_w + 2 * m.ring <= bw,
                    "text overflows at {size} {label}"
                );
                assert!(
                    m.text_h + 2 * m.ring <= bh,
                    "text overflows at {size} {label}"
                );
            }
        }
    }

    #[test]
    fn small_slots_show_a_bare_plus_for_overflow() {
        assert_eq!(Metrics::drawn_text(16, "9+"), "+");
        assert_eq!(Metrics::drawn_text(20, "9+"), "+");
        assert_eq!(Metrics::drawn_text(24, "9+"), "9+");
        assert_eq!(Metrics::drawn_text(16, "5"), "5");
    }

    #[test]
    fn badge_is_ringed_with_the_background_colour() {
        let style = BadgeStyle::from_palette(&Palette::default());
        let ring = style.ring;
        for size in ICON_SIZES {
            let badged = render_badged_icon(&base_icon(size), "3", &style);
            let (bx, by, _, bh) = badge_bounds(size, "3");
            let mid = |x: u32, y: u32| {
                let i = ((y * size + x) * 4) as usize;
                badged.pixels[i..i + 4].to_vec()
            };
            let left = mid(bx, by + bh / 2);
            assert_eq!(left[..3], ring, "size {size}");
            assert!(left[3] >= 240, "size {size}");
            let inner = mid(bx + 3, by + bh / 2);
            assert_eq!(inner[..3], style.fill, "size {size}");
        }
    }

    /// Lowest contrast the chosen digit colour may reach per built-in theme.
    const THEME_CONTRAST_FLOOR: [(&str, f32); 7] = [
        ("arcane", 5.5),
        ("dragonfire", 6.9),
        ("bubblegum", 6.0),
        ("glass", 6.3),
        ("hacker", 5.3),
        ("haze", 8.2),
        ("tron", 5.7),
    ];

    #[test]
    fn digit_colour_has_the_best_contrast_for_every_theme() {
        let registry = crate::theme::ThemeRegistry::builtin();
        for (id, floor) in THEME_CONTRAST_FLOOR {
            let spec = registry.get(id);
            assert_eq!(spec.id, id);
            let style = BadgeStyle::from_palette(&spec.palette);
            let chosen = text_contrast(style.text, style.fill);
            let white = text_contrast(TEXT_LIGHT, style.fill);
            let dark = text_contrast(TEXT_DARK, style.fill);
            println!("{id}: white {white:.2} dark {dark:.2} chosen {chosen:.2}");
            assert!(chosen >= white && chosen >= dark, "{id}: {chosen}");
            assert!(chosen >= floor, "{id}: contrast {chosen} below {floor}");
        }
    }

    #[test]
    fn high_contrast_ignores_the_theme_and_keeps_white_legible() {
        let registry = crate::theme::ThemeRegistry::builtin();
        let fixed = BadgeStyle::high_contrast();
        for id in [
            "arcane",
            "bubblegum",
            "dragonfire",
            "glass",
            "hacker",
            "haze",
            "tron",
        ] {
            let palette = registry.get(id).palette;
            let style = BadgeStyle::for_setting(TrayBadgeColours::HighContrast, &palette);
            assert_eq!(style, fixed, "{id}");
        }
        assert!(text_contrast(fixed.text, fixed.fill) >= 4.5);
    }

    #[test]
    fn theme_setting_follows_the_palette() {
        let registry = crate::theme::ThemeRegistry::builtin();
        for id in [
            "arcane",
            "bubblegum",
            "dragonfire",
            "glass",
            "hacker",
            "haze",
            "tron",
        ] {
            let palette = registry.get(id).palette;
            let style = BadgeStyle::for_setting(TrayBadgeColours::Theme, &palette);
            assert_eq!(style, BadgeStyle::from_palette(&palette), "{id}");
            assert_eq!(style.fill, badge_fill(&palette), "{id}");
            assert_eq!(style.text, badge_text(style.fill), "{id}");
        }
    }

    #[test]
    fn changing_the_setting_changes_the_rendered_icon() {
        let base = base_icon(32);
        let palette = Palette::default();
        let themed = render_badged_icon(
            &base,
            "3",
            &BadgeStyle::for_setting(TrayBadgeColours::Theme, &palette),
        );
        let fixed = render_badged_icon(
            &base,
            "3",
            &BadgeStyle::for_setting(TrayBadgeColours::HighContrast, &palette),
        );
        assert_ne!(themed.pixels, fixed.pixels);
    }

    #[test]
    fn bright_fills_get_dark_digits_and_dark_fills_light_digits() {
        assert_eq!(badge_text([0xFF, 0xB0, 0xC0]), TEXT_DARK);
        assert_eq!(badge_text([0x80, 0x00, 0x00]), TEXT_LIGHT);
    }

    #[test]
    fn every_digit_draws_light_pixels_inside_the_fill() {
        let style = BadgeStyle::from_palette(&Palette::default());
        for size in ICON_SIZES {
            for label in ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "9+"] {
                let badged = render_badged_icon(&Rgba::new(size), label, &style);
                let light = badged
                    .pixels
                    .chunks_exact(4)
                    .filter(|p| p[..3] == style.text && p[3] == 255)
                    .count();
                assert!(light >= 8, "size {size} label {label}: {light} text pixels");
            }
        }
    }

    /// Writes upscaled previews of every size and several counts when
    /// `UPLINK_TRAY_BADGE_DIR` names a directory; a no-op otherwise.
    #[test]
    fn write_badge_snapshots() {
        let Some(dir) = std::env::var_os("UPLINK_TRAY_BADGE_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("create snapshot dir");
        let style = BadgeStyle::from_palette(&Palette::default());
        const ZOOM: u32 = 8;
        const GAP: u32 = 2;
        let counts = [0u32, 1, 3, 9, 12];
        for size in ICON_SIZES {
            let cell = size * ZOOM;
            let sheet_w = (cell + GAP * ZOOM) * counts.len() as u32;
            let band = cell + GAP * ZOOM;
            let sheet_h = band * 2;
            let mut sheet = vec![0u8; (sheet_w * sheet_h * 4) as usize];
            for (row, bg) in [[0x20u8, 0x20, 0x20], [0xE8, 0xE8, 0xE8]]
                .iter()
                .enumerate()
            {
                for y in row as u32 * band..(row as u32 + 1) * band {
                    for x in 0..sheet_w {
                        let d = ((y * sheet_w + x) * 4) as usize;
                        sheet[d..d + 4].copy_from_slice(&[bg[0], bg[1], bg[2], 255]);
                    }
                }
                for (col, count) in counts.iter().enumerate() {
                    let base = base_icon(size);
                    let img = match badge_label(*count) {
                        Some(label) => render_badged_icon(&base, label, &style),
                        None => base,
                    };
                    let ox = col as u32 * (cell + GAP * ZOOM);
                    let oy = row as u32 * band;
                    for y in 0..cell {
                        for x in 0..cell {
                            let s = (((y / ZOOM) * size + x / ZOOM) * 4) as usize;
                            let a = f32::from(img.pixels[s + 3]) / 255.0;
                            let d = (((oy + y) * sheet_w + ox + x) * 4) as usize;
                            for c in 0..3 {
                                let v =
                                    f32::from(img.pixels[s + c]) * a + f32::from(bg[c]) * (1.0 - a);
                                sheet[d + c] = v.round() as u8;
                            }
                            sheet[d + 3] = 255;
                        }
                    }
                }
            }
            let file =
                std::fs::File::create(dir.join(format!("badge-{size}.png"))).expect("create png");
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), sheet_w, sheet_h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()
                .expect("png header")
                .write_image_data(&sheet)
                .expect("png data");
        }
    }
}
