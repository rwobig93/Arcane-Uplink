//! Kit component: themed window title bar with drag area and caption buttons.

use iced::border::Radius;
use iced::widget::{button, container, mouse_area, row, text};
use iced::{Alignment, Background, Border, Element, Length, Padding};

use crate::kit::focus_button::focus_button;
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
    corner_radius: f32,
    palette: Palette,
    actions: TitleBarActions<M>,
}

impl<'a, M: Clone + 'a> TitleBar<'a, M> {
    pub fn new(title: &'a str, palette: Palette, actions: TitleBarActions<M>) -> Self {
        Self {
            title,
            maximized: false,
            corner_radius: 0.0,
            palette,
            actions,
        }
    }

    pub fn maximized(mut self, maximized: bool) -> Self {
        self.maximized = maximized;
        self
    }

    /// Rounds the bar's top corners to match a rounded window; zero keeps them square.
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius.max(0.0);
        self
    }

    pub fn view(self) -> Element<'a, M> {
        let p = self.palette;
        let a = self.actions;
        let radius = self.corner_radius;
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
            caption(Icon::Minus, a.minimize, p, false, 0.0),
            caption(maximize, a.toggle_maximize, p, false, 0.0),
            caption(Icon::X, a.close, p, true, radius),
        ]
        .align_y(Alignment::Center)
        .height(Length::Fixed(HEIGHT));

        container(bar)
            .width(Length::Fill)
            .style(move |_| bar_style(p, radius))
            .into()
    }
}

fn top_radius(radius: f32) -> Radius {
    Radius::default().top_left(radius).top_right(radius)
}

fn bar_style(p: Palette, radius: f32) -> container::Style {
    container::Style {
        text_color: Some(p.text),
        // Scaled by the surface alpha so glass themes keep their translucency here.
        background: Some(Background::Color(with_alpha(p.raised, 0.96 * p.raised.a))),
        border: Border {
            color: with_alpha(p.border, p.border.a * 0.55),
            width: 1.0,
            radius: top_radius(radius),
        },
        ..container::Style::default()
    }
}

/// `radius` rounds the top-right corner so the close button hover follows a rounded window.
fn caption<'a, M: Clone + 'a>(
    icon: Icon,
    on_press: M,
    p: Palette,
    danger: bool,
    radius: f32,
) -> Element<'a, M> {
    focus_button(
        p,
        container(icon.view(14.0, p.text))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .on_press(on_press)
    .width(Length::Fixed(BUTTON_WIDTH))
    .height(Length::Fill)
    .padding(0)
    .ring_radius(radius)
    .style(move |_, status| caption_style(p, status, danger, radius))
    .into()
}

fn caption_style(p: Palette, status: button::Status, danger: bool, radius: f32) -> button::Style {
    let tint = if danger { p.danger } else { p.accent };
    let strength = match status {
        button::Status::Pressed => 0.34,
        button::Status::Hovered => 0.2,
        _ => 0.0,
    };
    button::Style {
        background: Some(Background::Color(with_alpha(tint, strength))),
        text_color: p.text,
        border: Border {
            radius: Radius::default().top_right(radius),
            ..Border::default()
        },
        ..button::Style::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> Palette {
        crate::theme::ThemeRegistry::builtin().get("tron").palette
    }

    #[test]
    fn a_square_bar_has_no_corner_radius() {
        let style = bar_style(palette(), 0.0);
        assert_eq!(style.border.radius, Radius::default());
        let close = caption_style(palette(), button::Status::Hovered, true, 0.0);
        assert_eq!(close.border.radius, Radius::default());
    }

    #[test]
    fn a_rounded_bar_rounds_only_the_top_corners() {
        let style = bar_style(palette(), 12.0);
        assert_eq!(
            style.border.radius,
            Radius::default().top_left(12.0).top_right(12.0)
        );
        let close = caption_style(palette(), button::Status::Hovered, true, 12.0);
        assert_eq!(close.border.radius, Radius::default().top_right(12.0));
    }
}
