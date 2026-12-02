//! Kit component: themed window title bar with drag area and caption buttons.

use iced::widget::{button, container, mouse_area, row, text};
use iced::{Alignment, Background, Border, Element, Length, Padding};

use crate::kit::icon::Icon;
use crate::theme::color::with_alpha;
use crate::theme::Palette;

/// Height of the bar in logical pixels.
pub const HEIGHT: f32 = 36.0;
const BUTTON_WIDTH: f32 = 46.0;

/// Messages the bar emits; the caller maps them to window tasks.
#[derive(Debug, Clone)]
pub struct TitleBarActions<M> {
    pub drag: M,
    pub toggle_maximize: M,
    pub system_menu: M,
    pub minimize: M,
    pub close: M,
}

pub struct TitleBar<'a, M> {
    title: &'a str,
    maximized: bool,
    palette: Palette,
    actions: TitleBarActions<M>,
}

impl<'a, M: Clone + 'a> TitleBar<'a, M> {
    pub fn new(title: &'a str, palette: Palette, actions: TitleBarActions<M>) -> Self {
        Self {
            title,
            maximized: false,
            palette,
            actions,
        }
    }

    pub fn maximized(mut self, maximized: bool) -> Self {
        self.maximized = maximized;
        self
    }

    pub fn view(self) -> Element<'a, M> {
        let p = self.palette;
        let a = self.actions;
        let drag = mouse_area(
            container(text(self.title).size(13).color(p.text_secondary))
                .padding(Padding::from([0.0, 14.0]))
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(a.drag)
        .on_double_click(a.toggle_maximize.clone())
        .on_right_press(a.system_menu);

        let maximize = if self.maximized {
            Icon::Copy
        } else {
            Icon::Square
        };
        let bar = row![
            drag,
            caption(Icon::Minus, a.minimize, p, false),
            caption(maximize, a.toggle_maximize, p, false),
            caption(Icon::X, a.close, p, true),
        ]
        .align_y(Alignment::Center)
        .height(Length::Fixed(HEIGHT));

        container(bar)
            .width(Length::Fill)
            .style(move |_| container::Style {
                text_color: Some(p.text),
                // Scaled by the surface alpha so glass themes keep their translucency here.
                background: Some(Background::Color(with_alpha(p.raised, 0.96 * p.raised.a))),
                border: Border {
                    color: with_alpha(p.border, p.border.a * 0.55),
                    width: 1.0,
                    ..Border::default()
                },
                ..container::Style::default()
            })
            .into()
    }
}

fn caption<'a, M: Clone + 'a>(icon: Icon, on_press: M, p: Palette, danger: bool) -> Element<'a, M> {
    button(
        container(icon.view(14.0, p.text))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .on_press(on_press)
    .width(Length::Fixed(BUTTON_WIDTH))
    .height(Length::Fill)
    .padding(0)
    .style(move |_, status| {
        let tint = if danger { p.danger } else { p.accent };
        let strength = match status {
            button::Status::Pressed => 0.34,
            button::Status::Hovered => 0.2,
            _ => 0.0,
        };
        button::Style {
            background: Some(Background::Color(with_alpha(tint, strength))),
            text_color: p.text,
            border: Border::default(),
            ..button::Style::default()
        }
    })
    .into()
}
