//! Report colours: the theme a report is rendered with.
//!
//! A theme arrives from the app as text, so every colour is parsed into an
//! [`Rgb`] here and only ever re-emitted from the parsed bytes (lowercase
//! `#rrggbb` or PDF colour components). Nothing the caller sent is copied into
//! markup, so a theme cannot inject CSS, SVG or PDF operators.
//!
//! Colour arithmetic is integer only (the sRGB linearisation is rounded to
//! fixed precision once per channel value), so the same theme produces the
//! same bytes on every platform.

use thiserror::Error;

/// WCAG 2 minimum contrast for normal-size text.
pub const MIN_TEXT_CONTRAST: f64 = 4.5;

/// The longest theme name accepted, in characters.
pub const MAX_THEME_NAME: usize = 64;

/// Why a theme was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ThemeError {
    #[error("theme colour `{role}` must be `#rrggbb`")]
    InvalidColor { role: &'static str },
    #[error("theme name is longer than {MAX_THEME_NAME} characters")]
    NameTooLong,
}

/// An opaque sRGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const WHITE: Rgb = Rgb(0xff, 0xff, 0xff);
    pub const BLACK: Rgb = Rgb(0, 0, 0);

    /// Parses exactly `#rrggbb` (either case). Short forms, names, alpha and
    /// anything else are refused rather than guessed at.
    pub fn parse_hex(text: &str) -> Option<Rgb> {
        let bytes = text.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(&text[at..at + 2], 16).ok();
        Some(Rgb(channel(1)?, channel(3)?, channel(5)?))
    }

    /// Lowercase `#rrggbb`, built from the parsed bytes.
    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    /// PDF colour components in `0..=1`, rounded to three decimals so the
    /// content stream stays short and fixed precision.
    pub fn pdf(self) -> [f32; 3] {
        let component = |value: u8| ((u32::from(value) * 1000 + 127) / 255) as f32 / 1000.0;
        [component(self.0), component(self.1), component(self.2)]
    }

    /// `percent` of the way from `self` to `other`, rounded per channel.
    pub fn mix(self, other: Rgb, percent: u8) -> Rgb {
        let percent = u32::from(percent.min(100));
        let blend = |from: u8, to: u8| {
            ((u32::from(from) * (100 - percent) + u32::from(to) * percent + 50) / 100) as u8
        };
        Rgb(
            blend(self.0, other.0),
            blend(self.1, other.1),
            blend(self.2, other.2),
        )
    }

    /// WCAG relative luminance in units of 1e-10.
    fn luminance_units(self) -> u64 {
        2126 * linear_micros(self.0) + 7152 * linear_micros(self.1) + 722 * linear_micros(self.2)
    }

    /// WCAG relative luminance in `0..=1`.
    pub fn luminance(self) -> f64 {
        self.luminance_units() as f64 / 1e10
    }

    /// WCAG contrast ratio, `1.0..=21.0`, order independent.
    pub fn contrast_ratio(self, other: Rgb) -> f64 {
        // 0.05 in the same 1e-10 units as `luminance_units`.
        const FLARE: u64 = 500_000_000;
        let a = self.luminance_units() + FLARE;
        let b = other.luminance_units() + FLARE;
        a.max(b) as f64 / a.min(b) as f64
    }

    /// Black or white, whichever reads better on `self`.
    pub fn ink(self) -> Rgb {
        if Rgb::WHITE.contrast_ratio(self) >= Rgb::BLACK.contrast_ratio(self) {
            Rgb::WHITE
        } else {
            Rgb::BLACK
        }
    }

    /// The lightest shade of `self` (mixed toward black in 1% steps) that
    /// reaches `ratio` against `background`; `self` when it already does.
    pub fn darkened_for(self, background: Rgb, ratio: f64) -> Rgb {
        (0..=100)
            .map(|percent| self.mix(Rgb::BLACK, percent))
            .find(|shade| shade.contrast_ratio(background) >= ratio)
            .unwrap_or(Rgb::BLACK)
    }
}

/// sRGB channel value to linear light, in millionths.
///
/// `powf` is the one platform-dependent operation here; rounding to six
/// decimals absorbs any last-bit difference between C runtimes (a test checks
/// that no channel value sits close enough to a rounding boundary to flip).
fn linear_micros(value: u8) -> u64 {
    (linear(value) * 1e6).round() as u64
}

fn linear(value: u8) -> f64 {
    let c = f64::from(value) / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Whether the theme is a dark or a light one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    /// The CSS `color-scheme` keyword.
    pub fn css(self) -> &'static str {
        match self {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        }
    }
}

/// The colour roles a report uses, all opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReportPalette {
    pub base: Rgb,
    pub panel: Rgb,
    pub border: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub accent2: Rgb,
    pub success: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
    pub info: Rgb,
}

impl ReportPalette {
    /// The app's default theme (`glass`), with its translucent border
    /// composited over the base.
    pub const GLASS: ReportPalette = ReportPalette {
        base: Rgb(0x03, 0x04, 0x06),
        panel: Rgb(0x0f, 0x14, 0x1d),
        border: Rgb(0x1b, 0x56, 0x6a),
        text: Rgb(0xf4, 0xf8, 0xff),
        text_muted: Rgb(0x7d, 0x89, 0x9c),
        accent: Rgb(0x3f, 0xd0, 0xff),
        accent2: Rgb(0xff, 0x4f, 0xd8),
        success: Rgb(0x4d, 0xff, 0x9a),
        warning: Rgb(0xff, 0xd2, 0x4d),
        danger: Rgb(0xff, 0x5c, 0x8a),
        info: Rgb(0x5c, 0xe1, 0xff),
    };

    /// Every role with its wire name, in a fixed order.
    pub fn roles(&self) -> [(&'static str, Rgb); 11] {
        [
            ("base", self.base),
            ("panel", self.panel),
            ("border", self.border),
            ("text", self.text),
            ("text_muted", self.text_muted),
            ("accent", self.accent),
            ("accent2", self.accent2),
            ("success", self.success),
            ("warning", self.warning),
            ("danger", self.danger),
            ("info", self.info),
        ]
    }

    /// The accent roles, which are the only colours a print-safe palette
    /// takes from the theme.
    pub fn accents(&self) -> [Rgb; 6] {
        [
            self.accent,
            self.accent2,
            self.success,
            self.warning,
            self.danger,
            self.info,
        ]
    }

    /// A faint tint of `color` over the base, for row and node fills.
    pub fn tint(&self, color: Rgb) -> Rgb {
        self.base.mix(color, 16)
    }
}

/// Uncontrolled text colours as they arrive from a caller, one per role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteInput<'a> {
    pub base: &'a str,
    pub panel: &'a str,
    pub border: &'a str,
    pub text: &'a str,
    pub text_muted: &'a str,
    pub accent: &'a str,
    pub accent2: &'a str,
    pub success: &'a str,
    pub warning: &'a str,
    pub danger: &'a str,
    pub info: &'a str,
}

impl PaletteInput<'_> {
    /// Parses every role; the first malformed one names the error.
    pub fn parse(&self) -> Result<ReportPalette, ThemeError> {
        let parse = |role: &'static str, text: &str| {
            Rgb::parse_hex(text).ok_or(ThemeError::InvalidColor { role })
        };
        Ok(ReportPalette {
            base: parse("base", self.base)?,
            panel: parse("panel", self.panel)?,
            border: parse("border", self.border)?,
            text: parse("text", self.text)?,
            text_muted: parse("text_muted", self.text_muted)?,
            accent: parse("accent", self.accent)?,
            accent2: parse("accent2", self.accent2)?,
            success: parse("success", self.success)?,
            warning: parse("warning", self.warning)?,
            danger: parse("danger", self.danger)?,
            info: parse("info", self.info)?,
        })
    }
}

/// A validated report theme.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReportTheme {
    name: String,
    mode: ThemeMode,
    colors: ReportPalette,
}

impl Default for ReportTheme {
    /// The app's default theme, so an unthemed report is still on brand.
    fn default() -> Self {
        Self {
            name: "Glass".into(),
            mode: ThemeMode::Dark,
            colors: ReportPalette::GLASS,
        }
    }
}

impl ReportTheme {
    /// A theme with a label-only `name`. Control characters in the name
    /// become spaces; a name over [`MAX_THEME_NAME`] characters is refused.
    pub fn new(name: &str, mode: ThemeMode, colors: ReportPalette) -> Result<Self, ThemeError> {
        if name.chars().count() > MAX_THEME_NAME {
            return Err(ThemeError::NameTooLong);
        }
        let name = name
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect::<String>()
            .trim()
            .to_string();
        Ok(Self { name, mode, colors })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn mode(&self) -> ThemeMode {
        self.mode
    }

    pub fn colors(&self) -> &ReportPalette {
        &self.colors
    }

    /// The same theme on white paper: dark text, neutral panels, and each
    /// accent darkened until it reaches [`MIN_TEXT_CONTRAST`] on white. Used
    /// for the PDF and the HTML print stylesheet.
    pub fn print_safe(&self) -> ReportTheme {
        const INK: Rgb = Rgb(0x0f, 0x17, 0x2a);
        const MUTED: Rgb = Rgb(0x47, 0x55, 0x69);
        let paper = Rgb::WHITE;
        let darken = |color: Rgb| color.darkened_for(paper, MIN_TEXT_CONTRAST);
        let accent = darken(self.colors.accent);
        ReportTheme {
            name: self.name.clone(),
            mode: ThemeMode::Light,
            colors: ReportPalette {
                base: paper,
                panel: paper.mix(accent, 5),
                border: paper.mix(INK, 22),
                text: INK,
                text_muted: MUTED,
                accent,
                accent2: darken(self.colors.accent2),
                success: darken(self.colors.success),
                warning: darken(self.colors.warning),
                danger: darken(self.colors.danger),
                info: darken(self.colors.info),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_six_digit_hex_colours_parse() {
        assert_eq!(Rgb::parse_hex("#3FD0ff"), Some(Rgb(0x3f, 0xd0, 0xff)));
        for hostile in [
            "#fff",
            "red",
            "#12345g",
            "#1234567",
            "#12345",
            "123456",
            " #123456",
            "#123456 ",
            "url(#a)",
            "#12\"456",
            "#12'456",
            "#123;56",
            "#ff0000ff",
            "",
            "#",
            "#ｆｆｆｆｆｆ",
        ] {
            assert_eq!(Rgb::parse_hex(hostile), None, "{hostile:?} must be refused");
        }
    }

    #[test]
    fn colours_are_re_emitted_from_the_parsed_bytes() {
        let color = Rgb::parse_hex("#ABCDEF").expect("valid");
        assert_eq!(color.hex(), "#abcdef");
        assert_eq!(Rgb::BLACK.pdf(), [0.0, 0.0, 0.0]);
        assert_eq!(Rgb::WHITE.pdf(), [1.0, 1.0, 1.0]);
        assert_eq!(Rgb(128, 0, 0).pdf()[0], 0.502);
    }

    #[test]
    fn contrast_matches_the_wcag_reference_values() {
        assert!((Rgb::BLACK.contrast_ratio(Rgb::WHITE) - 21.0).abs() < 1e-9);
        assert_eq!(Rgb::WHITE.contrast_ratio(Rgb::WHITE), 1.0);
        // #767676 is the well known lightest grey passing 4.5:1 on white.
        let grey = Rgb(0x76, 0x76, 0x76).contrast_ratio(Rgb::WHITE);
        assert!((4.5..4.6).contains(&grey), "{grey}");
        assert!(Rgb(0x77, 0x77, 0x77).contrast_ratio(Rgb::WHITE) < 4.5);
    }

    #[test]
    fn linearisation_is_stable_against_last_bit_differences() {
        for value in 0..=255u8 {
            let scaled = linear(value) * 1e6;
            let distance = (scaled.fract() - 0.5).abs();
            assert!(
                distance > 1e-6,
                "channel {value} sits on a rounding boundary ({scaled})"
            );
        }
    }

    #[test]
    fn mixing_is_integer_rounded_and_bounded() {
        assert_eq!(Rgb::BLACK.mix(Rgb::WHITE, 50), Rgb(128, 128, 128));
        assert_eq!(Rgb(10, 20, 30).mix(Rgb::WHITE, 0), Rgb(10, 20, 30));
        assert_eq!(Rgb(10, 20, 30).mix(Rgb::WHITE, 200), Rgb::WHITE);
    }

    #[test]
    fn print_safe_accents_reach_text_contrast_on_white() {
        let print = ReportTheme::default().print_safe();
        assert_eq!(print.mode(), ThemeMode::Light);
        assert_eq!(print.colors().base, Rgb::WHITE);
        for color in print.colors().accents() {
            assert!(
                color.contrast_ratio(Rgb::WHITE) >= MIN_TEXT_CONTRAST,
                "{color:?}"
            );
        }
        assert!(print.colors().text.contrast_ratio(Rgb::WHITE) >= MIN_TEXT_CONTRAST);
        assert!(print.colors().text_muted.contrast_ratio(Rgb::WHITE) >= MIN_TEXT_CONTRAST);
        // An accent that already passes is kept as is.
        assert_eq!(
            Rgb(0x1d, 0x4e, 0xd8).darkened_for(Rgb::WHITE, MIN_TEXT_CONTRAST),
            Rgb(0x1d, 0x4e, 0xd8)
        );
        assert_eq!(print, ReportTheme::default().print_safe(), "deterministic");
    }

    #[test]
    fn every_extreme_accent_can_be_made_print_safe() {
        for channel in [0u8, 64, 128, 192, 255] {
            for color in [
                Rgb(channel, 255, 255),
                Rgb(255, channel, 255),
                Rgb(255, 255, channel),
                Rgb(channel, channel, channel),
            ] {
                let shade = color.darkened_for(Rgb::WHITE, MIN_TEXT_CONTRAST);
                assert!(shade.contrast_ratio(Rgb::WHITE) >= MIN_TEXT_CONTRAST);
            }
        }
    }

    #[test]
    fn names_are_capped_and_stripped_of_control_characters() {
        let theme =
            ReportTheme::new(" Night\u{7}\nOwl ", ThemeMode::Dark, ReportPalette::GLASS).unwrap();
        assert_eq!(theme.name(), "Night  Owl");
        assert_eq!(
            ReportTheme::new(&"x".repeat(65), ThemeMode::Dark, ReportPalette::GLASS),
            Err(ThemeError::NameTooLong)
        );
        assert!(ReportTheme::new(&"x".repeat(64), ThemeMode::Dark, ReportPalette::GLASS).is_ok());
    }

    #[test]
    fn a_malformed_role_is_named_in_the_error() {
        let valid = "#000000";
        let input = PaletteInput {
            base: valid,
            panel: valid,
            border: valid,
            text: valid,
            text_muted: valid,
            accent: valid,
            accent2: valid,
            success: valid,
            warning: "#fff;}body{",
            danger: valid,
            info: valid,
        };
        assert_eq!(
            input.parse(),
            Err(ThemeError::InvalidColor { role: "warning" })
        );
    }
}
