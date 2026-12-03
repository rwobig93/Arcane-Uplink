//! Kit component: a filter box with a keyboard-focusable clear button, plus the matching rule
//! pages use to apply the query.

use iced::widget::{row, text, text_input};
use iced::{Alignment, Element, Length};

use crate::kit::focus_button::focus_button;
use crate::theme::{ButtonKind, Palette};

pub struct SearchField<'a, M> {
    placeholder: &'a str,
    value: &'a str,
    on_input: Box<dyn Fn(String) -> M + 'a>,
    width: Length,
}

impl<'a, M: Clone + 'a> SearchField<'a, M> {
    /// `on_input` receives the whole new query; clearing sends an empty one.
    pub fn new(placeholder: &'a str, value: &'a str, on_input: impl Fn(String) -> M + 'a) -> Self {
        Self {
            placeholder,
            value,
            on_input: Box::new(on_input),
            width: Length::Fixed(260.0),
        }
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let clear = (!self.value.is_empty()).then(|| (self.on_input)(String::new()));
        let input = text_input(self.placeholder, self.value)
            .on_input(self.on_input)
            .size(13)
            .padding([6, 10])
            .width(self.width)
            .style(p.text_input());
        let clear = focus_button(p, text("Clear").size(13))
            .padding([5, 12])
            .style(p.button(ButtonKind::Ghost))
            .on_press_maybe(clear);
        row![input, clear]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    }
}

/// Whether `haystack` contains every whitespace-separated term of `query`, ignoring case. An
/// empty query matches everything.
pub fn matches(query: &str, haystack: &str) -> bool {
    let haystack = haystack.to_lowercase();
    query
        .split_whitespace()
        .all(|term| haystack.contains(&term.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn empty_query_matches_everything() {
        assert!(matches("", "anything"));
        assert!(matches("   ", ""));
    }

    #[test]
    fn matching_ignores_case() {
        assert!(matches("cpu", "CPU temperature"));
        assert!(matches("CPU", "cpu temperature"));
    }

    #[test]
    fn every_term_must_match() {
        assert!(matches("disk read", "Disk read (MiB/s)"));
        assert!(matches("read   disk", "Disk read (MiB/s)"));
        assert!(!matches("disk write", "Disk read (MiB/s)"));
    }
}
