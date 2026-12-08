//! Colour parsing and interpolation. Theme files spell colours as `#rrggbb` or `#rrggbbaa`.

use iced::Color;

pub fn parse_hex(value: &str) -> Result<Color, String> {
    let digits = value
        .strip_prefix('#')
        .ok_or_else(|| format!("colour `{value}` must start with `#`"))?;
    if !matches!(digits.len(), 6 | 8) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("colour `{value}` must be `#rrggbb` or `#rrggbbaa`"));
    }
    let byte = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).unwrap_or(0);
    let alpha = if digits.len() == 8 { byte(6) } else { 255 };
    Ok(Color::from_rgba8(
        byte(0),
        byte(2),
        byte(4),
        f32::from(alpha) / 255.0,
    ))
}

/// An opaque `#rrggbb` colour; `#rrggbbaa` and anything without the `#` is rejected.
pub fn parse_opaque_hex(value: &str) -> Option<Color> {
    if value.len() != 7 {
        return None;
    }
    parse_hex(value).ok()
}

pub fn to_hex(color: Color) -> String {
    let [r, g, b, a] = color.into_rgba8();
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let l = |x: f32, y: f32| x + (y - x) * t;
    Color::from_rgba(l(a.r, b.r), l(a.g, b.g), l(a.b, b.b), l(a.a, b.a))
}

pub fn with_alpha(color: Color, alpha: f32) -> Color {
    Color { a: alpha, ..color }
}

/// Serde adapter storing an [`iced::Color`] as a hex string.
pub mod serde_hex {
    use iced::Color;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(color: &Color, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&super::to_hex(*color))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Color, D::Error> {
        let text = String::deserialize(deserializer)?;
        super::parse_hex(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_with_and_without_alpha() {
        assert_eq!(parse_hex("#ff0000").unwrap(), Color::from_rgb8(255, 0, 0));
        let c = parse_hex("#00ff0080").unwrap();
        assert!((c.a - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn rejects_malformed() {
        for bad in ["ff0000", "#ff00", "#gg0000", "#ff00000", ""] {
            assert!(parse_hex(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn opaque_hex_takes_only_hash_and_six_digits() {
        assert_eq!(
            parse_opaque_hex("#ff8800"),
            Some(Color::from_rgb8(255, 136, 0))
        );
        for bad in [
            "#ff880080",
            "ff8800",
            "#ff880",
            "#gg8800",
            " #ff8800",
            "#ff8800 ",
            "",
        ] {
            assert_eq!(parse_opaque_hex(bad), None, "{bad}");
        }
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(to_hex(parse_hex("#3fd0ff73").unwrap()), "#3fd0ff73");
        assert_eq!(to_hex(parse_hex("#05070a").unwrap()), "#05070a");
    }
}
