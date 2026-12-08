//! Fixed-size card around a gauge: a one-line detail title on top, the gauge, an optional footer.
//!
//! The title row is always reserved and never wraps, so every card has the same outer size
//! whatever the title says or whether it has one.

use std::borrow::Cow;

use iced::widget::text::Wrapping;
use iced::widget::{column, container, text};
use iced::{Alignment, Element, Length};

use crate::format::truncate_chars;
use crate::kit::panel::Panel;
use crate::kit::tooltip::Tooltip;
use crate::theme::Palette;

/// Outer width of every card.
pub const WIDTH: f32 = 164.0;
/// Height reserved for the title row.
pub const TITLE_HEIGHT: f32 = 16.0;
/// Longest title shown before it is cut with an ellipsis.
pub const TITLE_MAX_CHARS: usize = 26;

const PADDING: f32 = 8.0;
const TITLE_SIZE: f32 = 11.0;

pub struct GaugeCard<'a, M> {
    gauge: Element<'a, M>,
    title: Option<&'a str>,
    hint: Option<String>,
    footer: Option<Element<'a, M>>,
}

impl<'a, M: 'a> GaugeCard<'a, M> {
    pub fn new(gauge: impl Into<Element<'a, M>>) -> Self {
        Self {
            gauge: gauge.into(),
            title: None,
            hint: None,
            footer: None,
        }
    }

    pub fn title(mut self, title: Option<&'a str>) -> Self {
        self.title = title;
        self
    }

    /// Extra text shown in the tooltip under the full title.
    pub fn hint(mut self, hint: Option<String>) -> Self {
        self.hint = hint;
        self
    }

    pub fn footer(mut self, footer: Option<Element<'a, M>>) -> Self {
        self.footer = footer;
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let (shown, tip) = title_parts(self.title, self.hint.as_deref());
        let title: Element<'a, M> = container(
            text(shown.into_owned())
                .size(TITLE_SIZE)
                .color(p.text_muted)
                .wrapping(Wrapping::None),
        )
        .width(Length::Fill)
        .height(Length::Fixed(TITLE_HEIGHT))
        .align_x(Alignment::Center)
        .clip(true)
        .into();
        let title = match tip {
            Some(tip) => Tooltip::new(title, tip).view(p),
            None => title,
        };
        let mut body = column![title, self.gauge]
            .spacing(4)
            .align_x(Alignment::Center)
            .width(Length::Fill);
        if let Some(footer) = self.footer {
            body = body.push(footer);
        }
        Panel::new(body)
            .padding(PADDING)
            .width(Length::Fixed(WIDTH))
            .view(p)
    }
}

/// The title as drawn, and the tooltip text when the title was cut or a hint exists.
fn title_parts<'t>(title: Option<&'t str>, hint: Option<&str>) -> (Cow<'t, str>, Option<String>) {
    let shown = title.map_or(Cow::Borrowed(""), |t| truncate_chars(t, TITLE_MAX_CHARS));
    let cut = title.is_some_and(|t| shown != t);
    let tip = match (title, hint) {
        (Some(t), Some(h)) => Some(format!("{t}\n{h}")),
        (Some(t), None) if cut => Some(t.to_owned()),
        (None, Some(h)) => Some(h.to_owned()),
        _ => None,
    };
    (shown, tip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_title_is_cut_to_the_limit_and_the_tooltip_keeps_it_whole() {
        let long = "x".repeat(40);
        let (shown, tip) = title_parts(Some(&long), Some("Link speed detected"));
        assert_eq!(shown.chars().count(), TITLE_MAX_CHARS);
        assert!(shown.ends_with('\u{2026}'));
        assert_eq!(tip, Some(format!("{long}\nLink speed detected")));
    }

    #[test]
    fn a_short_title_without_a_hint_needs_no_tooltip() {
        let (shown, tip) = title_parts(Some("8 cores"), None);
        assert_eq!(shown, "8 cores");
        assert_eq!(tip, None);
    }

    #[test]
    fn a_cut_title_without_a_hint_still_gets_a_tooltip() {
        let long = "y".repeat(TITLE_MAX_CHARS + 1);
        let (_, tip) = title_parts(Some(&long), None);
        assert_eq!(tip, Some(long));
    }

    #[test]
    fn a_missing_title_reserves_an_empty_row() {
        let (shown, tip) = title_parts(None, None);
        assert_eq!(shown, "");
        assert_eq!(tip, None);
        assert_eq!(title_parts(None, Some("hint")).1.as_deref(), Some("hint"));
    }

    #[test]
    fn the_card_builds_with_and_without_title_and_footer() {
        let p = Palette::default();
        let _bare: Element<'_, ()> = GaugeCard::new(text("g")).view(p);
        let _full: Element<'_, ()> = GaugeCard::new(text("g"))
            .title(Some("title"))
            .hint(Some("hint".into()))
            .footer(Some(text("f").into()))
            .view(p);
    }
}
