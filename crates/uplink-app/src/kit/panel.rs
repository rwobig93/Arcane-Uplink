//! Base chrome for cards and sections: border, raised fill, optional title, footer and glow.

use iced::widget::{column, container, text};
use iced::{Background, Border, Color, Element, Length, Padding, Shadow, Theme};

use crate::theme::style::glow_shadow;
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
            Some(color) => glow_shadow(color, 0.18 * self.intensity, 16.0),
            None => Shadow::default(),
        };
        container(body)
            .padding(self.padding)
            .width(self.width)
            .height(self.height)
            .style(move |_: &Theme| container::Style {
                text_color: Some(p.text),
                background: Some(Background::Color(p.raised)),
                border: Border {
                    color: p.border,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                shadow,
                snap: false,
            })
            .into()
    }
}
