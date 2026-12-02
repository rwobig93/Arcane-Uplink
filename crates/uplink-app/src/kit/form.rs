//! Small form building blocks shared by editors and list views: fields, inputs, switches, cards
//! and buttons.

use iced::widget::{column, container, row, space, text, text_input, toggler};
use iced::{Alignment, Background, Border, Element, Length, Theme};

use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::theme::color::with_alpha;
use crate::theme::{ButtonKind, Palette};

/// Hoverable "i" marker explaining a field.
pub fn field_help<'a, M: 'a>(p: Palette, help: &'static str) -> Element<'a, M> {
    let glyph = container(text("i").size(11).color(p.text_secondary).center())
        .width(16)
        .height(16)
        .center_x(16)
        .center_y(16)
        .style(move |_: &Theme| container::Style {
            border: Border {
                color: with_alpha(p.text_secondary, 0.7),
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        });
    Tooltip::new(glyph, help)
        .position(crate::kit::tooltip::Position::Right)
        .view(p)
}

/// Field caption, with a help marker when `help` is given.
pub fn caption<'a, M: 'a>(
    p: Palette,
    label: &'static str,
    help: Option<&'static str>,
) -> Element<'a, M> {
    let mut line = row![text(label).size(13).color(p.text_secondary)]
        .spacing(6)
        .align_y(Alignment::Center);
    if let Some(help) = help {
        line = line.push(field_help(p, help));
    }
    line.into()
}

/// A caption above its control.
pub fn field<'a, M: 'a>(
    p: Palette,
    label: &'static str,
    help: Option<&'static str>,
    control: impl Into<Element<'a, M>>,
) -> Element<'a, M> {
    column![caption(p, label, help), control.into()]
        .spacing(4)
        .width(Length::Fill)
        .into()
}

pub fn input<'a, M: Clone + 'a>(
    p: Palette,
    placeholder: &str,
    value: &str,
    on_input: impl Fn(String) -> M + 'a,
) -> iced::widget::TextInput<'a, M> {
    text_input(placeholder, value)
        .on_input(on_input)
        .size(13)
        .padding([6, 10])
        .style(p.text_input())
}

pub fn error_text<'a, M: 'a>(p: Palette, message: impl Into<String>) -> Element<'a, M> {
    text(message.into()).size(12).color(p.danger).into()
}

/// Error line below a control. The slot is always present, empty when there is no error, so the
/// widget tree around the control keeps its shape and the control keeps keyboard focus as the
/// error appears and clears.
pub fn error_slot<'a, M: 'a>(p: Palette, message: Option<String>) -> Element<'a, M> {
    match message {
        Some(message) => container(error_text(p, message))
            .padding(iced::Padding {
                top: 4.0,
                ..iced::Padding::ZERO
            })
            .width(Length::Fill)
            .into(),
        // A fixed zero size would be dropped by `column!` as void, changing the child count.
        None => container(space()).width(Length::Fill).into(),
    }
}

pub fn warning_text<'a, M: 'a>(p: Palette, message: impl Into<String>) -> Element<'a, M> {
    text(message.into()).size(12).color(p.warning).into()
}

pub fn muted_text<'a, M: 'a>(p: Palette, message: impl Into<String>) -> Element<'a, M> {
    text(message.into()).size(12).color(p.text_muted).into()
}

/// Toggle button for a multi-select option.
pub fn chip<'a, M: Clone + 'a>(
    p: Palette,
    label: impl Into<String>,
    selected: bool,
    message: M,
) -> Element<'a, M> {
    let kind = if selected {
        ButtonKind::Primary
    } else {
        ButtonKind::Ghost
    };
    focus_button(p, text(label.into()).size(12))
        .padding([3, 10])
        .style(p.button(kind))
        .on_press(message)
        .into()
}

pub fn action_button<'a, M: Clone + 'a>(
    p: Palette,
    label: impl Into<String>,
    kind: ButtonKind,
    message: Option<M>,
) -> Element<'a, M> {
    focus_button(p, text(label.into()).size(13))
        .padding([6, 12])
        .style(p.button(kind))
        .on_press_maybe(message)
        .into()
}

pub fn small_button<'a, M: Clone + 'a>(
    p: Palette,
    label: impl Into<String>,
    kind: ButtonKind,
    message: Option<M>,
) -> Element<'a, M> {
    focus_button(p, text(label.into()).size(12))
        .padding([3, 10])
        .style(p.button(kind))
        .on_press_maybe(message)
        .into()
}

pub fn switch<'a, M: 'a>(
    p: Palette,
    label: &'static str,
    value: bool,
    on_toggle: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    toggler(value)
        .label(label)
        .size(18)
        .text_size(13)
        .on_toggle(on_toggle)
        .style(p.toggler())
        .into()
}

/// Rounded surface used for list rows.
pub fn card<'a, M: 'a>(p: Palette, content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content)
        .padding([8, 12])
        .width(Length::Fill)
        .style(move |_: &Theme| container::Style {
            background: Some(Background::Color(with_alpha(p.raised, 0.8))),
            border: Border {
                color: with_alpha(p.border, 0.5),
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
}

/// A list cell of a fixed or proportional width, vertically centred.
pub fn cell<'a, M: 'a>(width: Length, content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content)
        .width(width)
        .align_y(Alignment::Center)
        .into()
}

pub fn spacer<'a, M: 'a>() -> Element<'a, M> {
    space().width(Length::Fill).into()
}
