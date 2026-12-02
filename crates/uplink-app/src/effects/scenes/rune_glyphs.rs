//! Rune stroke data for the Arcane scene: normalised polylines in the unit box.
//!
//! Coordinates are `(x, y)` with `y` pointing down; the glyph's upright
//! direction is towards `y = 0`.

/// A stroke is an open polyline; a closed shape repeats its first point.
pub type Stroke = &'static [(f32, f32)];

/// One rune: a name and the strokes that draw it.
#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    pub name: &'static str,
    pub strokes: &'static [Stroke],
}

macro_rules! glyph {
    ($name:literal, $($stroke:expr),+ $(,)?) => {
        Glyph { name: $name, strokes: &[$(&$stroke),+] }
    };
}

/// The 24 Elder Futhark runes.
pub const GLYPHS: [Glyph; 24] = [
    glyph!(
        "fehu",
        [(0.3, 0.0), (0.3, 1.0)],
        [(0.3, 0.3), (0.8, 0.05)],
        [(0.3, 0.6), (0.8, 0.35)]
    ),
    glyph!("uruz", [(0.2, 1.0), (0.2, 0.0), (0.8, 0.3), (0.8, 1.0)]),
    glyph!(
        "thurisaz",
        [(0.3, 0.0), (0.3, 1.0)],
        [(0.3, 0.2), (0.8, 0.5), (0.3, 0.8)]
    ),
    glyph!(
        "ansuz",
        [(0.3, 0.0), (0.3, 1.0)],
        [(0.3, 0.1), (0.8, 0.35)],
        [(0.3, 0.4), (0.8, 0.65)]
    ),
    glyph!(
        "raidho",
        [(0.25, 0.0), (0.25, 1.0)],
        [(0.25, 0.0), (0.75, 0.25), (0.25, 0.5), (0.8, 1.0)]
    ),
    glyph!("kenaz", [(0.75, 0.1), (0.25, 0.5), (0.75, 0.9)]),
    glyph!("gebo", [(0.2, 0.1), (0.8, 0.9)], [(0.8, 0.1), (0.2, 0.9)]),
    glyph!(
        "wunjo",
        [(0.3, 0.0), (0.3, 1.0)],
        [(0.3, 0.0), (0.8, 0.25), (0.3, 0.5)]
    ),
    glyph!(
        "hagalaz",
        [(0.25, 0.0), (0.25, 1.0)],
        [(0.75, 0.0), (0.75, 1.0)],
        [(0.25, 0.35), (0.75, 0.65)]
    ),
    glyph!(
        "nauthiz",
        [(0.5, 0.0), (0.5, 1.0)],
        [(0.25, 0.3), (0.75, 0.7)]
    ),
    glyph!("isa", [(0.5, 0.0), (0.5, 1.0)]),
    glyph!(
        "jera",
        [(0.5, 0.0), (0.2, 0.25), (0.5, 0.5)],
        [(0.5, 0.5), (0.8, 0.75), (0.5, 1.0)]
    ),
    glyph!(
        "eihwaz",
        [(0.5, 0.0), (0.5, 1.0)],
        [(0.5, 0.0), (0.8, 0.2)],
        [(0.5, 1.0), (0.2, 0.8)]
    ),
    glyph!(
        "perthro",
        [(0.25, 0.0), (0.75, 0.2), (0.25, 0.4)],
        [(0.25, 0.0), (0.25, 1.0), (0.75, 0.8), (0.25, 0.6)]
    ),
    glyph!(
        "algiz",
        [(0.5, 0.0), (0.5, 1.0)],
        [(0.5, 0.5), (0.2, 0.15)],
        [(0.5, 0.5), (0.8, 0.15)]
    ),
    glyph!("sowilo", [(0.7, 0.0), (0.3, 0.35), (0.7, 0.65), (0.3, 1.0)]),
    glyph!(
        "tiwaz",
        [(0.5, 0.0), (0.5, 1.0)],
        [(0.2, 0.35), (0.5, 0.0), (0.8, 0.35)]
    ),
    glyph!(
        "berkano",
        [(0.25, 0.0), (0.25, 1.0)],
        [
            (0.25, 0.0),
            (0.75, 0.25),
            (0.25, 0.5),
            (0.75, 0.75),
            (0.25, 1.0)
        ]
    ),
    glyph!(
        "ehwaz",
        [(0.2, 0.0), (0.2, 1.0)],
        [(0.8, 0.0), (0.8, 1.0)],
        [(0.2, 0.0), (0.5, 0.3), (0.8, 0.0)]
    ),
    glyph!(
        "mannaz",
        [(0.2, 0.0), (0.2, 1.0)],
        [(0.8, 0.0), (0.8, 1.0)],
        [(0.2, 0.0), (0.8, 0.5)],
        [(0.8, 0.0), (0.2, 0.5)]
    ),
    glyph!("laguz", [(0.3, 0.0), (0.3, 1.0)], [(0.3, 0.0), (0.75, 0.3)]),
    glyph!(
        "ingwaz",
        [(0.5, 0.0), (0.8, 0.5), (0.5, 1.0), (0.2, 0.5), (0.5, 0.0)]
    ),
    glyph!(
        "dagaz",
        [(0.2, 0.0), (0.2, 1.0), (0.8, 0.0), (0.8, 1.0), (0.2, 0.0)]
    ),
    glyph!(
        "othala",
        [(0.5, 0.0), (0.2, 0.35), (0.8, 0.9)],
        [(0.5, 0.0), (0.8, 0.35), (0.2, 0.9)]
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_has_strokes_inside_the_unit_box() {
        for glyph in GLYPHS {
            assert!(!glyph.strokes.is_empty(), "{} has no strokes", glyph.name);
            for stroke in glyph.strokes {
                assert!(stroke.len() >= 2, "{} has a degenerate stroke", glyph.name);
                for &(x, y) in *stroke {
                    assert!(
                        (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                        "{} point ({x}, {y}) is outside the unit box",
                        glyph.name
                    );
                }
            }
        }
    }

    #[test]
    fn glyph_names_are_unique() {
        let mut names: Vec<_> = GLYPHS.iter().map(|g| g.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), GLYPHS.len());
    }
}
