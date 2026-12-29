//! Resolved colour roles, mirroring the React token roles.

use iced::{Color, Theme};
use serde::{Deserialize, Serialize};

use super::color::{lerp_color, parse_hex, serde_hex};

fn c(hex: &str) -> Color {
    parse_hex(hex).unwrap_or(Color::BLACK)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Palette {
    #[serde(with = "serde_hex")]
    pub base: Color,
    #[serde(with = "serde_hex")]
    pub raised: Color,
    #[serde(with = "serde_hex")]
    pub panel: Color,
    #[serde(with = "serde_hex")]
    pub border: Color,
    #[serde(with = "serde_hex")]
    pub border_strong: Color,
    #[serde(with = "serde_hex")]
    pub text: Color,
    #[serde(with = "serde_hex")]
    pub text_secondary: Color,
    #[serde(with = "serde_hex")]
    pub text_muted: Color,
    #[serde(with = "serde_hex")]
    pub text_inverse: Color,
    #[serde(with = "serde_hex")]
    pub accent: Color,
    #[serde(with = "serde_hex")]
    pub accent2: Color,
    #[serde(with = "serde_hex")]
    pub success: Color,
    #[serde(with = "serde_hex")]
    pub warning: Color,
    #[serde(with = "serde_hex")]
    pub danger: Color,
    #[serde(with = "serde_hex")]
    pub info: Color,
    #[serde(with = "serde_hex")]
    pub glow: Color,
    #[serde(with = "serde_hex")]
    pub glow2: Color,
    #[serde(with = "serde_hex")]
    pub focus_ring: Color,
    /// Alpha of the [`Palette::control`] fill. Not part of a theme file; the glass mode sets it
    /// so controls stay see-through over a scene and opaque where nothing shows through.
    #[serde(skip)]
    pub control_alpha: f32,
    /// Radius of the window's bottom corners, so a dialog backdrop that reaches them follows the
    /// shape. Not part of a theme file.
    #[serde(skip)]
    pub scrim_radius: f32,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            base: c("#030406"),
            raised: c("#0a0e15"),
            panel: c("#0f141d"),
            border: c("#3fd0ff66"),
            border_strong: c("#3fd0ffb3"),
            text: c("#f4f8ff"),
            text_secondary: c("#b0bccf"),
            text_muted: c("#7d899c"),
            text_inverse: c("#030406"),
            accent: c("#3fd0ff"),
            accent2: c("#ff4fd8"),
            success: c("#4dff9a"),
            warning: c("#ffd24d"),
            danger: c("#ff5c8a"),
            info: c("#5ce1ff"),
            glow: c("#3fd0ff"),
            glow2: c("#ff4fd8"),
            focus_ring: c("#ff4fd8"),
            control_alpha: 1.0,
            scrim_radius: 0.0,
        }
    }
}

impl Palette {
    /// Fill for buttons, inputs, pick lists and chips: halfway between panel and base so it
    /// reads apart from `raised` cards, at `control_alpha`.
    pub fn control(&self) -> Color {
        let mixed = lerp_color(self.panel, self.base, 0.5);
        Color {
            a: self.control_alpha,
            ..mixed
        }
    }

    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let m = |a: Color, b: Color| lerp_color(a, b, t);
        Self {
            base: m(self.base, other.base),
            raised: m(self.raised, other.raised),
            panel: m(self.panel, other.panel),
            border: m(self.border, other.border),
            border_strong: m(self.border_strong, other.border_strong),
            text: m(self.text, other.text),
            text_secondary: m(self.text_secondary, other.text_secondary),
            text_muted: m(self.text_muted, other.text_muted),
            text_inverse: m(self.text_inverse, other.text_inverse),
            accent: m(self.accent, other.accent),
            accent2: m(self.accent2, other.accent2),
            success: m(self.success, other.success),
            warning: m(self.warning, other.warning),
            danger: m(self.danger, other.danger),
            info: m(self.info, other.info),
            glow: m(self.glow, other.glow),
            glow2: m(self.glow2, other.glow2),
            focus_ring: m(self.focus_ring, other.focus_ring),
            control_alpha: self.control_alpha + (other.control_alpha - self.control_alpha) * t,
            scrim_radius: other.scrim_radius,
        }
    }

    /// iced theme carrying the base colours so unstyled widgets stay legible.
    pub fn to_theme(self) -> Theme {
        Theme::custom(
            "Arcane Uplink",
            iced::theme::Palette {
                background: self.base,
                text: self.text,
                primary: self.accent,
                success: self.success,
                warning: self.warning,
                danger: self.danger,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_matches_the_bundled_glass_theme() {
        let spec: serde_json::Value =
            serde_json::from_str(include_str!("../../assets/themes/glass.json")).unwrap();
        let glass: Palette = serde_json::from_value(spec["palette"].clone()).unwrap();
        assert_eq!(Palette::default(), glass);
    }
}
