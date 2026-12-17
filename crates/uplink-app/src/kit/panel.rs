//! Base chrome for cards and sections: border, raised fill, optional title, footer and glow.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Shadow, Theme};

use crate::theme::color::with_alpha;
use crate::theme::style::{alpha, glow_shadow_with};
use crate::theme::Palette;

pub struct Panel<'a, M> {
    content: Element<'a, M>,
    title: Option<String>,
    footer: Option<Element<'a, M>>,
    glow: Option<Color>,
    intensity: f32,
    padding: Padding,
    width: Length,
    height: Length,
}

impl<'a, M: 'a> Panel<'a, M> {
    pub fn new(content: impl Into<Element<'a, M>>) -> Self {
        Self {
            content: content.into(),
            title: None,
            footer: None,
            glow: None,
            intensity: 1.0,
            padding: Padding::new(14.0),
            width: Length::Fill,
            height: Length::Shrink,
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

    /// Glows in `color` around the panel.
    pub fn glow(mut self, color: Color) -> Self {
        self.glow = Some(color);
        self
    }

    /// Scales the glow; pass the active theme's effects intensity (0 disables it).
    pub fn intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity.max(0.0);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let mut body = column![].spacing(10);
        if let Some(title) = self.title {
            body = body.push(text(title).size(14).color(p.text_secondary));
        }
        body = body.push(self.content);
        if let Some(footer) = self.footer {
            body = body.push(footer);
        }
        let shadow = match self.glow {
            Some(color) => glow_shadow_with(color, 0.18, 16.0, self.intensity),
            None => Shadow::default(),
        };
        container(body)
            .padding(self.padding)
            .width(self.width)
            .height(self.height)
            .style(panel_style(p, shadow))
            .into()
    }
}

fn panel_style(p: Palette, shadow: Shadow) -> impl Fn(&Theme) -> container::Style {
    let card = p.card();
    move |theme| container::Style {
        shadow,
        ..card(theme)
    }
}

/// Bordered block with a title bar over a body, and an optional right-aligned header slot.
///
/// Any titled block in a dialog or detail view uses this, never a bare title above content.
pub struct Section<'a, M> {
    title: String,
    header: Option<Element<'a, M>>,
    content: Element<'a, M>,
    width: Length,
    height: Length,
}

impl<'a, M: 'a> Section<'a, M> {
    pub fn new(title: impl Into<String>, content: impl Into<Element<'a, M>>) -> Self {
        Self {
            title: title.into(),
            header: None,
            content: content.into(),
            width: Length::Fill,
            height: Length::Shrink,
        }
    }

    /// Element shown at the right end of the title bar, such as a chevron or status.
    pub fn header(mut self, header: impl Into<Element<'a, M>>) -> Self {
        self.header = Some(header.into());
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    /// A non-shrinking height also stretches the body, for content that fills the space.
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let mut bar = row![text(self.title).size(14).color(p.text_secondary)]
            .spacing(8)
            .align_y(Alignment::Center);
        if let Some(header) = self.header {
            bar = bar.push(space().width(Length::Fill)).push(header);
        }
        let title_bar =
            container(bar)
                .padding([8, 12])
                .width(Length::Fill)
                .style(move |_: &Theme| container::Style {
                    background: Some(Background::Color(title_fill(p))),
                    ..Default::default()
                });
        let divider = container(space().height(Length::Fixed(1.0)))
            .width(Length::Fill)
            .style(move |_: &Theme| container::Style {
                background: Some(Background::Color(p.border)),
                ..Default::default()
            });
        let body_height = if self.height == Length::Shrink {
            Length::Shrink
        } else {
            Length::Fill
        };
        let body = container(self.content)
            .padding(12)
            .width(Length::Fill)
            .height(body_height);
        container(column![title_bar, divider, body])
            .width(self.width)
            .height(self.height)
            .clip(true)
            .style(move |_: &Theme| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(body_fill(p))),
                border: Border {
                    color: p.border,
                    width: 1.0,
                    radius: 8.0.into(),
                },
                shadow: Shadow::default(),
                snap: false,
            })
            .into()
    }
}

/// Title bar fill; denser than the body so the bar reads darker.
fn title_fill(p: Palette) -> Color {
    with_alpha(p.base, alpha::INSET_FILL)
}

fn body_fill(p: Palette) -> Color {
    with_alpha(p.base, 0.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_card_and_panel_share_background_and_border() {
        let p = Palette::default();
        let theme = Theme::Dark;
        let form = crate::kit::form::card_style(p)(&theme);
        let panel = panel_style(p, Shadow::default())(&theme);
        assert_eq!(form.background, panel.background);
        assert_eq!(form.border, panel.border);
    }

    #[test]
    fn section_builds_with_and_without_header() {
        let p = Palette::default();
        let _plain: Element<'_, ()> = Section::new("Title", text("body")).view(p);
        let _with: Element<'_, ()> = Section::new("Title", text("body"))
            .header(text("v"))
            .view(p);
        let _sized: Element<'_, ()> = Section::new("Title", text("body"))
            .width(Length::Shrink)
            .height(Length::Fill)
            .view(p);
    }

    #[test]
    fn the_title_bar_is_denser_than_the_body() {
        let p = Palette::default();
        let (title, body) = (title_fill(p), body_fill(p));
        assert_eq!((title.r, title.g, title.b), (body.r, body.g, body.b));
        assert!(title.a > body.a);
    }
}
