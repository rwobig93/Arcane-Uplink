//! Text encoding and glyph metrics for the PDF base-14 fonts.
//!
//! Reports use four of the standard fonts every PDF reader ships: Helvetica,
//! Helvetica-Bold and Helvetica-Oblique for text, Courier for addresses. None
//! is embedded, so the advance widths have to be known here to measure, wrap
//! and truncate text. Helvetica-Oblique is Helvetica slanted: its AFM widths
//! are identical, so it shares the Helvetica table.
//!
//! The Helvetica tables are the `WX` values of the Adobe Core14 AFM files
//! (`Helvetica.afm` and `Helvetica-Bold.afm`, "Copyright (c) 1985, 1987, 1989,
//! 1990, 1997 Adobe Systems Incorporated", Version 002.000, UniqueID 43054 and
//! 43052), mapped through WinAnsiEncoding (PDF 32000-1 Annex D). The copies
//! read were the ones shipped by matplotlib (`mpl-data/fonts/pdfcorefonts`)
//! and Apache PDFBox (`resources/afm`); their widths agree. Courier is fixed
//! pitch at 600/1000 em for every glyph.
//!
//! Arial and Liberation Sans are metric compatible with Helvetica, and Courier
//! New and Liberation Mono with Courier, so the same widths also lay out the
//! HTML report's SVG.

/// One of the base-14 faces a report draws with - never an embedded font file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    /// Helvetica.
    Regular,
    /// Helvetica-Bold.
    Bold,
    /// Courier, for addresses and other fixed-pitch values.
    Mono,
    /// Helvetica-Oblique, for asides such as caveats.
    Italic,
}

impl Face {
    pub const ALL: [Face; 4] = [Face::Regular, Face::Bold, Face::Mono, Face::Italic];

    /// The PDF `/BaseFont` name.
    pub fn base_font(self) -> &'static str {
        match self {
            Face::Regular => "Helvetica",
            Face::Bold => "Helvetica-Bold",
            Face::Mono => "Courier",
            Face::Italic => "Helvetica-Oblique",
        }
    }

    /// The name this face is registered under in a page's resources.
    pub fn resource(self) -> &'static str {
        match self {
            Face::Regular => "F1",
            Face::Bold => "F2",
            Face::Mono => "F3",
            Face::Italic => "F4",
        }
    }

    /// A CSS font stack with the same metrics, for SVG text.
    pub fn css_family(self) -> &'static str {
        match self {
            Face::Regular | Face::Bold | Face::Italic => {
                "Helvetica,Arial,'Liberation Sans',sans-serif"
            }
            Face::Mono => "'Courier New',Courier,'Liberation Mono',monospace",
        }
    }

    /// Advance width of one WinAnsi code in 1/1000 em.
    pub fn advance(self, code: u8) -> u16 {
        let table = match self {
            Face::Mono => return COURIER_WIDTH,
            Face::Regular | Face::Italic => &HELVETICA,
            Face::Bold => &HELVETICA_BOLD,
        };
        match code
            .checked_sub(FIRST_CODE)
            .map(|index| table[usize::from(index)])
        {
            Some(width) if width > 0 => width,
            _ => FALLBACK_WIDTH,
        }
    }

    /// Width of `text` at `size` points, measured as it will be drawn (after
    /// WinAnsi encoding, so a replaced character measures as `?`).
    pub fn text_width(self, size: f32, text: &str) -> f32 {
        let units: u32 = text
            .chars()
            .map(|ch| u32::from(self.advance(encode_char(ch))))
            .sum();
        units as f32 * size / 1000.0
    }

    /// `text` shortened with a trailing ellipsis so it fits in `max_width`
    /// points; unchanged when it already fits.
    pub fn truncate(self, size: f32, text: &str, max_width: f32) -> String {
        if self.text_width(size, text) <= max_width {
            return text.to_string();
        }
        let budget = max_width - self.text_width(size, ELLIPSIS);
        let mut used = 0.0;
        let mut kept = String::new();
        for ch in text.chars() {
            let width = f32::from(self.advance(encode_char(ch))) * size / 1000.0;
            if used + width > budget {
                break;
            }
            used += width;
            kept.push(ch);
        }
        let kept = kept.trim_end();
        if kept.is_empty() && budget < 0.0 {
            return String::new();
        }
        format!("{kept}{ELLIPSIS}")
    }
}

/// The truncation marker; WinAnsi has it as one glyph (0x85).
pub const ELLIPSIS: &str = "\u{2026}";

const FIRST_CODE: u8 = 0x20;
const COURIER_WIDTH: u16 = 600;
/// Width used for a code the font leaves undefined (never reached through
/// [`encode`], which only produces defined codes).
const FALLBACK_WIDTH: u16 = 556;

/// WinAnsi byte for `ch`; `?` when the encoding has no such character.
pub fn encode_char(ch: char) -> u8 {
    let code = ch as u32;
    match code {
        0x20..=0x7E | 0xA0..=0xFF => code as u8,
        _ => WIN_ANSI_HIGH
            .iter()
            .find(|(unicode, _)| *unicode == code)
            .map_or(b'?', |(_, byte)| *byte),
    }
}

/// WinAnsi bytes for `text`. A character outside the encoding becomes `?` - a
/// report must still render, and the HTML export keeps the full-fidelity text.
pub fn encode(text: &str) -> Vec<u8> {
    text.chars().map(encode_char).collect()
}

/// Whether every character of `text` survives WinAnsi encoding.
pub fn is_encodable(text: &str) -> bool {
    text.chars().all(|ch| ch == '?' || encode_char(ch) != b'?')
}

/// The WinAnsi codes 0x80-0x9F, which are not Latin-1, by Unicode scalar.
const WIN_ANSI_HIGH: [(u32, u8); 27] = [
    (0x20AC, 0x80),
    (0x201A, 0x82),
    (0x0192, 0x83),
    (0x201E, 0x84),
    (0x2026, 0x85),
    (0x2020, 0x86),
    (0x2021, 0x87),
    (0x02C6, 0x88),
    (0x2030, 0x89),
    (0x0160, 0x8A),
    (0x2039, 0x8B),
    (0x0152, 0x8C),
    (0x017D, 0x8E),
    (0x2018, 0x91),
    (0x2019, 0x92),
    (0x201C, 0x93),
    (0x201D, 0x94),
    (0x2022, 0x95),
    (0x2013, 0x96),
    (0x2014, 0x97),
    (0x02DC, 0x98),
    (0x2122, 0x99),
    (0x0161, 0x9A),
    (0x203A, 0x9B),
    (0x0153, 0x9C),
    (0x017E, 0x9E),
    (0x0178, 0x9F),
];

/// Helvetica advance widths for WinAnsi 0x20..=0xFF; 0 marks an undefined code.
#[rustfmt::skip]
const HELVETICA: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 0,
    556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0,
    0, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0, 500, 667,
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333,
    400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500,
];

/// Helvetica-Bold advance widths for WinAnsi 0x20..=0xFF; 0 marks an undefined code.
#[rustfmt::skip]
const HELVETICA_BOLD: [u16; 224] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611,
    611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584, 0,
    556, 0, 278, 556, 500, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0,
    0, 278, 278, 500, 500, 350, 556, 1000, 333, 1000, 556, 333, 944, 0, 500, 667,
    278, 333, 556, 556, 556, 556, 280, 556, 333, 737, 370, 556, 584, 333, 737, 333,
    400, 584, 333, 333, 333, 611, 556, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    722, 722, 722, 722, 722, 722, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 556, 556, 556, 556, 556, 278, 278, 278, 278,
    611, 611, 611, 611, 611, 611, 611, 584, 611, 611, 611, 611, 611, 556, 611, 556,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_glyph_widths_match_the_afm_files() {
        assert_eq!(Face::Regular.advance(b' '), 278);
        assert_eq!(Face::Regular.advance(b'A'), 667);
        assert_eq!(Face::Regular.advance(b'i'), 222);
        assert_eq!(Face::Regular.advance(b'W'), 944);
        assert_eq!(Face::Regular.advance(b'@'), 1015);
        assert_eq!(Face::Bold.advance(b'@'), 975);
        assert_eq!(Face::Bold.advance(b'b'), 611);
        assert_eq!(Face::Regular.advance(0x85), 1000, "ellipsis");
        assert_eq!(Face::Regular.advance(0xE9), 556, "eacute");
        assert_eq!(Face::Mono.advance(b'i'), 600);
        assert_eq!(Face::Mono.advance(b'W'), 600);
        for code in 0x20..=0xFFu8 {
            assert_eq!(Face::Italic.advance(code), Face::Regular.advance(code));
        }
    }

    #[test]
    fn widths_of_known_strings() {
        // H 722 + e 556 + l 222 + l 222 + o 556 = 2278 units.
        assert_eq!(Face::Regular.text_width(10.0, "Hello"), 22.78);
        assert_eq!(Face::Mono.text_width(10.0, "192.0.2.1"), 54.0);
        assert_eq!(Face::Regular.text_width(10.0, ""), 0.0);
        assert!(Face::Bold.text_width(9.0, "Example") > Face::Regular.text_width(9.0, "Example"));
    }

    #[test]
    fn width_grows_with_every_added_character() {
        let text = "AS64500 Example Transit \u{e9}\u{2026}";
        let mut previous = 0.0;
        for end in text.char_indices().map(|(at, ch)| at + ch.len_utf8()) {
            let width = Face::Regular.text_width(9.0, &text[..end]);
            assert!(width > previous, "{:?}", &text[..end]);
            previous = width;
        }
    }

    #[test]
    fn an_unencodable_character_measures_as_the_question_mark_it_becomes() {
        assert_eq!(
            Face::Regular.text_width(10.0, "\u{2192}"),
            Face::Regular.text_width(10.0, "?")
        );
        // Every code the encoder can produce has a defined width.
        for code in (0x20..=0xFFu8).filter(|code| *code != 0x7F) {
            let ch = char::from(code);
            let byte = encode_char(ch);
            assert!(Face::Regular.advance(byte) > 0 && Face::Bold.advance(byte) > 0);
        }
        // Undefined codes fall back to a typical width.
        assert_eq!(Face::Regular.advance(0x81), FALLBACK_WIDTH);
        assert_eq!(Face::Bold.advance(0x10), FALLBACK_WIDTH);
    }

    #[test]
    fn truncation_fits_the_width_and_marks_the_cut() {
        let text = "AS64500 Example Transit Networks Incorporated";
        let short = Face::Regular.truncate(8.0, text, 80.0);
        assert!(short.ends_with(ELLIPSIS));
        assert!(Face::Regular.text_width(8.0, &short) <= 80.0);
        assert!(text.starts_with(short.trim_end_matches(ELLIPSIS)));
        assert_eq!(Face::Regular.truncate(8.0, "AS1", 80.0), "AS1");
        assert_eq!(Face::Regular.truncate(8.0, text, 1.0), "");
    }

    #[test]
    fn encoding_maps_windows_1252_and_replaces_the_rest() {
        assert_eq!(encode("ok"), b"ok");
        assert_eq!(encode("\u{e9}"), vec![0xE9]);
        assert_eq!(encode("\u{2026}\u{20ac}\u{2013}"), vec![0x85, 0x80, 0x96]);
        assert_eq!(encode("\u{2192}\t\u{80}"), b"???");
        assert!(is_encodable("Caf\u{e9}?"));
        assert!(!is_encodable("\u{65e5}\u{672c}"));
    }
}
