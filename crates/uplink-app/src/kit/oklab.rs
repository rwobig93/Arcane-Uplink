//! The OKLab colour space, where distance follows how different two colours look.

use iced::Color;

/// A colour as lightness, chroma and hue (radians) in OKLab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    pub l: f32,
    pub c: f32,
    pub h: f32,
}

fn lab(color: Color) -> [f32; 3] {
    let [r, g, b, _] = color.into_linear();
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_993 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.283_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// Euclidean distance in OKLab, ignoring alpha; 0 for identical colours, 1 from black to white.
pub fn distance(a: Color, b: Color) -> f32 {
    lab(a)
        .into_iter()
        .zip(lab(b))
        .map(|(x, y)| (x - y).powi(2))
        .sum::<f32>()
        .sqrt()
}

impl Oklch {
    pub fn from_color(color: Color) -> Self {
        let [l, a, b] = lab(color);
        Self {
            l,
            c: a.hypot(b),
            h: b.atan2(a),
        }
    }

    /// The opaque sRGB colour, with channels outside the gamut clipped.
    pub fn to_color(self) -> Color {
        let (a, b) = (self.c * self.h.cos(), self.c * self.h.sin());
        let l = (self.l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let m = (self.l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let s = (self.l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        let clip = |v: f32| v.clamp(0.0, 1.0);
        Color::from_linear_rgba(
            clip(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s),
            clip(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s),
            clip(-0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s),
            1.0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_to_white_is_one_and_colours_round_trip() {
        assert!((distance(Color::BLACK, Color::WHITE) - 1.0).abs() < 1e-3);
        for color in [
            Color::from_rgb8(63, 208, 255),
            Color::from_rgb8(255, 92, 138),
        ] {
            let back = Oklch::from_color(color).to_color();
            assert!(distance(color, back) < 1e-3, "{color:?} {back:?}");
        }
    }
}
