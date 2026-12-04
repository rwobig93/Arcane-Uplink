//! Expand/collapse section. The owner keeps the open flag and flips it on the toggle message.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length};

use crate::kit::focus_button::focus_button;
use crate::theme::Palette;

pub struct Disclosure<'a, M> {
    title: String,
    content: Element<'a, M>,
    open: bool,
    on_toggle: M,
}

impl<'a, M: Clone + 'a> Disclosure<'a, M> {
    /// `on_toggle` is the message that flips the owner's open flag.
    pub fn new(
        title: impl Into<String>,
        open: bool,
        on_toggle: M,
        content: impl Into<Element<'a, M>>,
    ) -> Self {
        Self {
            title: title.into(),
            content: content.into(),
            open,
            on_toggle,
        }
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let marker = if self.open { "\u{2212}" } else { "+" };
        let header = focus_button(
            p,
            row![
                text(marker).size(14).color(p.accent).width(14),
                text(self.title).size(14).color(p.text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([8, 12])
        .ring_radius(8.0)
        .on_press(self.on_toggle)
        .style(p.text_hover_button());

        let mut body = column![header];
        if self.open {
            body = body.push(container(self.content).padding([4, 12]));
        }
        container(body).width(Length::Fill).style(p.card()).into()
    }
}
