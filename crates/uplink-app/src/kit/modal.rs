//! Dialog over a dimming scrim, layered on top of the page it blocks.
//!
//! The scrim swallows pointer input meant for the page, and the page is inert while the dialog is
//! open: it gets no key presses and Tab / Shift+Tab only cycle through the dialog. Escape is
//! delivered by the owner (see [`is_escape`]) because iced widgets receive keys only through
//! subscriptions or focus.

use iced::keyboard::key::Named;
use iced::keyboard::Key;
use iced::widget::{button, column, container, mouse_area, opaque, row, space, stack, text};
use iced::{Alignment, Background, Border, Element, Length, Theme};

use crate::kit::focus_button::{focus_button, inert};
use crate::theme::color::with_alpha;
use crate::theme::style::glow_shadow;
use crate::theme::Palette;

/// What asked the dialog to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissSource {
    Escape,
    Scrim,
    CloseButton,
}

/// Whether a dismissal from `source` is honoured. A dialog that is not dismissible closes only
/// through its own footer actions.
pub fn allows_dismiss(dismissible: bool, _source: DismissSource) -> bool {
    dismissible
}

pub fn is_escape(key: &Key) -> bool {
    matches!(key, Key::Named(Named::Escape))
}

pub struct Modal<'a, M> {
    base: Element<'a, M>,
    body: Element<'a, M>,
    title: Option<String>,
    footer: Option<Element<'a, M>>,
    on_close: M,
    dismissible: bool,
    max_width: f32,
}

impl<'a, M: Clone + 'a> Modal<'a, M> {
    /// `base` is the page underneath; `on_close` is sent for every honoured dismissal.
    pub fn new(
        base: impl Into<Element<'a, M>>,
        body: impl Into<Element<'a, M>>,
        on_close: M,
    ) -> Self {
        Self {
            base: base.into(),
            body: body.into(),
            title: None,
            footer: None,
            on_close,
            dismissible: true,
            max_width: 440.0,
        }
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn footer(mut self, footer: impl Into<Element<'a, M>>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    pub fn dismissible(mut self, dismissible: bool) -> Self {
        self.dismissible = dismissible;
        self
    }

    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = width;
        self
    }

    /// Message to dispatch when `source` asks to close, honouring [`Self::dismissible`].
    pub fn dismiss_message(&self, source: DismissSource) -> Option<M> {
        allows_dismiss(self.dismissible, source).then(|| self.on_close.clone())
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let scrim_close = self.dismiss_message(DismissSource::Scrim);
        let mut dialog = column![].spacing(14);
        if self.title.is_some() || self.dismissible {
            let mut header = row![].align_y(Alignment::Center);
            if let Some(title) = &self.title {
                header = header.push(text(title.clone()).size(18).color(p.text));
            }
            header = header.push(space().width(Length::Fill));
            if let Some(close) = self.dismiss_message(DismissSource::CloseButton) {
                header = header.push(
                    focus_button(p, text("\u{00d7}").size(18).color(p.text_secondary))
                        .padding([0, 8])
                        .ring_radius(6.0)
                        .on_press(close)
                        .style(move |_: &Theme, status| button::Style {
                            background: Some(Background::Color(with_alpha(
                                p.accent,
                                if status == button::Status::Hovered {
                                    0.15
                                } else {
                                    0.0
                                },
                            ))),
                            text_color: p.text_secondary,
                            border: Border {
                                radius: 6.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }),
                );
            }
            dialog = dialog.push(header);
        }
        dialog = dialog.push(self.body);
        if let Some(footer) = self.footer {
            dialog = dialog.push(footer);
        }

        let panel = container(dialog)
            .padding(22)
            .max_width(self.max_width)
            .style(move |_: &Theme| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(p.panel)),
                border: Border {
                    color: p.border_strong,
                    width: 1.0,
                    radius: 12.0.into(),
                },
                shadow: glow_shadow(p.glow, 0.3, 28.0),
                snap: false,
            });

        let mut scrim = mouse_area(
            container(opaque(panel))
                .center(Length::Fill)
                .padding(24)
                .style(p.scrim()),
        );
        if let Some(close) = scrim_close {
            scrim = scrim.on_press(close);
        }
        stack![inert(self.base), opaque(scrim)].into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Close;

    fn modal(dismissible: bool) -> Modal<'static, Close> {
        Modal::new(space(), space(), Close).dismissible(dismissible)
    }

    #[test]
    fn dismissible_modal_honours_every_source() {
        let m = modal(true);
        for source in [
            DismissSource::Escape,
            DismissSource::Scrim,
            DismissSource::CloseButton,
        ] {
            assert_eq!(m.dismiss_message(source), Some(Close));
        }
    }

    #[test]
    fn locked_modal_ignores_escape_scrim_and_close_button() {
        let m = modal(false);
        for source in [
            DismissSource::Escape,
            DismissSource::Scrim,
            DismissSource::CloseButton,
        ] {
            assert_eq!(m.dismiss_message(source), None);
        }
    }

    #[test]
    fn only_escape_counts_as_escape() {
        assert!(is_escape(&Key::Named(Named::Escape)));
        assert!(!is_escape(&Key::Named(Named::Enter)));
    }
}
