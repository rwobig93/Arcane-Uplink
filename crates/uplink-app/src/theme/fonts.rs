//! Bundled fonts. Faces are variable TTFs; iced only loads TTF/OTF, not WOFF2.

use std::borrow::Cow;

use iced::advanced::text::Shaping;
use iced::Font;

use super::spec::Typography;

pub const INTER: &[u8] = include_bytes!("../../assets/fonts/Inter.ttf");
pub const JETBRAINS_MONO: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono.ttf");
pub const ORBITRON: &[u8] = include_bytes!("../../assets/fonts/Orbitron.ttf");
pub const LUCIDE: &[u8] = include_bytes!("../../assets/fonts/Lucide.ttf");

/// Family names the bundled faces register under.
const BUNDLED: &[&str] = &["Inter", "JetBrains Mono", "Orbitron"];

/// Font data to pass to `iced::application(..).font(..)` at startup.
pub fn bundled() -> [Cow<'static, [u8]>; 4] {
    [
        Cow::Borrowed(INTER),
        Cow::Borrowed(JETBRAINS_MONO),
        Cow::Borrowed(ORBITRON),
        Cow::Borrowed(LUCIDE),
    ]
}

/// Resolves a theme's family name to a font. Only bundled families are honoured (fonts are
/// builtin-only); anything else uses the system default.
pub fn font_for(family: &str) -> Font {
    BUNDLED
        .iter()
        .find(|name| **name == family)
        .map_or(Font::DEFAULT, |name| Font::with_name(name))
}

/// Basic shaping is enough, and cheaper, for the Latin-only bundled faces; the system default
/// font may need fallback and complex scripts.
pub fn shaping_for(family: &str) -> Shaping {
    if BUNDLED.contains(&family) {
        Shaping::Basic
    } else {
        Shaping::Advanced
    }
}

impl Typography {
    pub fn body_font(&self) -> Font {
        font_for(&self.family)
    }

    pub fn mono_font(&self) -> Font {
        font_for(&self.mono)
    }

    pub fn display_font(&self) -> Font {
        font_for(&self.display)
    }

    pub fn body_shaping(&self) -> Shaping {
        shaping_for(&self.family)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_families_resolve_and_others_fall_back() {
        assert_eq!(font_for("Inter"), Font::with_name("Inter"));
        assert_eq!(font_for("Comic Sans"), Font::DEFAULT);
        assert_eq!(shaping_for("Orbitron"), Shaping::Basic);
        assert_eq!(shaping_for("Comic Sans"), Shaping::Advanced);
    }

    #[test]
    fn font_data_is_ttf() {
        for data in [INTER, JETBRAINS_MONO, ORBITRON, LUCIDE] {
            assert_eq!(&data[..4], &[0, 1, 0, 0]);
        }
    }
}
