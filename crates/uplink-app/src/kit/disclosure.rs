//! Expand/collapse section. The owner keeps the open flag and flips it on the toggle message.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Element, Length, Theme};

use crate::kit::focus_button::focus_button;
use crate::theme::color::with_alpha;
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
        .style(move |_: &Theme, status| {
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(Background::Color(with_alpha(
                    p.accent,
                    if hovered { 0.1 } else { 0.0 },
                ))),
                text_color: p.text,
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        });

        let mut body = column![header];
        if self.open {
            body = body.push(container(self.content).padding([4, 12]));
        }
        container(body)
            .width(Length::Fill)
            .style(move |_: &Theme| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(p.raised)),
                border: Border {
                    color: p.border,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}
