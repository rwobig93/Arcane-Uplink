//! Hue/saturation/value view of a colour for the colour editor sliders.

use iced::Color;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hsv {
    /// Degrees, 0..=360.
    pub h: f32,
    pub s: f32,
    pub v: f32,
    pub a: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Hue,
    Saturation,
    Value,
    Alpha,
}

impl Channel {
    pub const ALL: [Self; 4] = [Self::Hue, Self::Saturation, Self::Value, Self::Alpha];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hue => "H",
            Self::Saturation => "S",
            Self::Value => "V",
            Self::Alpha => "A",
        }
    }

    pub fn max(self) -> f32 {
        match self {
            Self::Hue => 360.0,
            _ => 1.0,
        }
    }
}

impl Hsv {
    pub fn from_color(color: Color) -> Self {
        let max = color.r.max(color.g).max(color.b);
        let min = color.r.min(color.g).min(color.b);
        let delta = max - min;
        let h = if delta <= f32::EPSILON {
            0.0
        } else if max == color.r {
            60.0 * ((color.g - color.b) / delta).rem_euclid(6.0)
        } else if max == color.g {
            60.0 * ((color.b - color.r) / delta + 2.0)
        } else {
            60.0 * ((color.r - color.g) / delta + 4.0)
        };
        Self {
            h,
            s: if max <= f32::EPSILON {
                0.0
            } else {
                delta / max
            },
            v: max,
            a: color.a,
        }
    }

    pub fn to_color(self) -> Color {
        let h = self.h.rem_euclid(360.0) / 60.0;
        let chroma = self.v * self.s;
        let x = chroma * (1.0 - (h % 2.0 - 1.0).abs());
        let (r, g, b) = match h as u32 {
            0 => (chroma, x, 0.0),
            1 => (x, chroma, 0.0),
            2 => (0.0, chroma, x),
            3 => (0.0, x, chroma),
            4 => (x, 0.0, chroma),
            _ => (chroma, 0.0, x),
        };
        let m = self.v - chroma;
        Color::from_rgba(r + m, g + m, b + m, self.a)
    }

    pub fn get(self, channel: Channel) -> f32 {
        match channel {
            Channel::Hue => self.h,
            Channel::Saturation => self.s,
            Channel::Value => self.v,
            Channel::Alpha => self.a,
        }
    }

    pub fn with(mut self, channel: Channel, value: f32) -> Self {
        let value = value.clamp(0.0, channel.max());
        match channel {
            Channel::Hue => self.h = value,
            Channel::Saturation => self.s = value,
            Channel::Value => self.v = value,
            Channel::Alpha => self.a = value,
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::color::{parse_hex, to_hex};

    #[test]
    fn hex_survives_a_round_trip_through_hsv() {
        for hex in [
            "#3fd0ff",
            "#ff0000",
            "#05070a",
            "#ffffff",
            "#7fffd480",
            "#808080",
        ] {
            let color = parse_hex(hex).unwrap();
            assert_eq!(to_hex(Hsv::from_color(color).to_color()), hex);
        }
    }

    #[test]
    fn channel_edits_clamp() {
        let hsv = Hsv::from_color(Color::WHITE).with(Channel::Hue, 999.0);
        assert_eq!(hsv.h, 360.0);
        assert_eq!(hsv.with(Channel::Alpha, -1.0).a, 0.0);
    }
}
