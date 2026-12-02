use iced::theme::Palette;
use iced::{Color, Theme};

/// Accent presets offered by the theme switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preset {
    #[default]
    Cyan,
    Magenta,
    Lime,
    Amber,
    Violet,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Preset::Cyan,
        Preset::Magenta,
        Preset::Lime,
        Preset::Amber,
        Preset::Violet,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Cyan => "Cyan",
            Preset::Magenta => "Magenta",
            Preset::Lime => "Lime",
            Preset::Amber => "Amber",
            Preset::Violet => "Violet",
        }
    }
}

/// Semantic colour roles, mirroring `ThemeColors` in the React app's `themes.ts`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeonPalette {
    pub base: Color,
    pub raised: Color,
    pub panel: Color,
    pub text: Color,
    pub text_dim: Color,
    pub accent: Color,
    pub accent2: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
}

fn hex(rgb: u32) -> Color {
    Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let l = |x: f32, y: f32| x + (y - x) * t;
    Color::from_rgba(l(a.r, b.r), l(a.g, b.g), l(a.b, b.b), l(a.a, b.a))
}

pub fn with_alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

impl NeonPalette {
    pub fn preset(preset: Preset) -> Self {
        let (accent, accent2) = match preset {
            Preset::Cyan => (0x3fd0ff, 0x7fffd4),
            Preset::Magenta => (0xff3df2, 0xff8ad8),
            Preset::Lime => (0xa6ff3d, 0x4de8ff),
            Preset::Amber => (0xffb703, 0xff5233),
            Preset::Violet => (0x9d5cff, 0x4de8ff),
        };
        Self {
            base: hex(0x05070a),
            raised: hex(0x0b0f15),
            panel: hex(0x121821),
            text: hex(0xf2f6ff),
            text_dim: hex(0xa9b4c8),
            accent: hex(accent),
            accent2: hex(accent2),
            success: hex(0x5cff8f),
            warning: hex(0xffd166),
            danger: hex(0xff6b8b),
        }
    }

    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let c = |a: Color, b: Color| lerp_color(a, b, t);
        Self {
            base: c(self.base, other.base),
            raised: c(self.raised, other.raised),
            panel: c(self.panel, other.panel),
            text: c(self.text, other.text),
            text_dim: c(self.text_dim, other.text_dim),
            accent: c(self.accent, other.accent),
            accent2: c(self.accent2, other.accent2),
            success: c(self.success, other.success),
            warning: c(self.warning, other.warning),
            danger: c(self.danger, other.danger),
        }
    }

    pub fn to_theme(self) -> Theme {
        Theme::custom(
            "Neon",
            Palette {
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
