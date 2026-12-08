//! Plain-text helpers.

use std::borrow::Cow;

/// Cuts `text` to at most `max` characters, ending in `…` when anything was removed.
pub fn truncate_chars(text: &str, max: usize) -> Cow<'_, str> {
    if text.chars().count() <= max {
        return Cow::Borrowed(text);
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_within_the_limit_is_untouched() {
        assert_eq!(truncate_chars("short", 10), "short");
        assert!(matches!(truncate_chars("short", 10), Cow::Borrowed(_)));
    }

    #[test]
    fn text_at_the_exact_limit_is_untouched() {
        assert_eq!(truncate_chars("abcde", 5), "abcde");
    }

    #[test]
    fn overflow_ends_in_an_ellipsis_within_the_limit() {
        let cut = truncate_chars("abcdef", 5);
        assert_eq!(cut, "abcd\u{2026}");
        assert_eq!(cut.chars().count(), 5);
    }

    #[test]
    fn multi_byte_characters_are_cut_on_a_char_boundary() {
        let cut = truncate_chars("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}", 4);
        assert_eq!(cut, "\u{e9}\u{e9}\u{e9}\u{2026}");
    }
}
