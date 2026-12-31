//! View helpers shared by the settings sections.

use iced::widget::Id;
use iced::widget::{column, container, row, text, text_input, Row};
use iced::{Alignment, Element, Length};

use crate::kit::badge::{Badge, Tone};
use crate::kit::focus_button::focus_button;
use crate::kit::panel::Panel;
use crate::kit::scroll::ScrollPage;
use crate::kit::toggle::toggle;
use crate::shell::ctx::AppCtx;
use crate::theme::{ButtonKind, Palette};

/// Where an agent-backed save stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Save {
    #[default]
    Idle,
    Pending,
    Done,
    /// A value that failed validation before anything was sent; shown inline.
    Failed(String),
}

impl Save {
    pub fn is_pending(&self) -> bool {
        matches!(self, Save::Pending)
    }

    /// Records a save's outcome: success shows the badge, a failure goes to a toast titled
    /// `title` and leaves the section idle.
    pub fn finish<T>(
        &mut self,
        title: &str,
        result: &Result<T, super::client::Failure>,
        ctx: &mut AppCtx,
    ) {
        *self = match result {
            Ok(_) => Save::Done,
            Err(failure) => {
                ctx.toast_failure(title, failure);
                Save::Idle
            }
        };
    }

    /// The "Saved" or "Not saved" feedback line; empty while idle or pending.
    pub fn view<'a, M: 'a>(&self, done_label: &'a str, p: Palette) -> Element<'a, M> {
        match self {
            Save::Done => Badge::new(done_label).tone(Tone::Success).view(p),
            Save::Failed(message) => column![
                Badge::new("Not saved").tone(Tone::Danger).view(p),
                text(message.clone()).size(12).color(p.danger),
            ]
            .spacing(4)
            .into(),
            Save::Idle | Save::Pending => column![].into(),
        }
    }
}

pub fn panel<'a, M: 'a>(
    title: &'a str,
    body: impl Into<Element<'a, M>>,
    p: Palette,
) -> Element<'a, M> {
    Panel::new(body).title(title).view(p)
}

pub fn hint<'a, M: 'a>(content: impl text::IntoFragment<'a>, p: Palette) -> Element<'a, M> {
    text(content).size(12).color(p.text_secondary).into()
}

pub fn error_line<'a, M: 'a>(content: impl text::IntoFragment<'a>, p: Palette) -> Element<'a, M> {
    text(content).size(12).color(p.danger).into()
}

/// A label above its control.
pub fn field<'a, M: 'a>(
    label: impl Into<String>,
    control: impl Into<Element<'a, M>>,
    p: Palette,
) -> Element<'a, M> {
    column![text(label.into()).size(13).color(p.text), control.into()]
        .spacing(6)
        .into()
}

/// A row of mutually exclusive buttons.
pub fn choices<'a, T, M>(
    options: &[(T, &'static str)],
    current: T,
    message: impl Fn(T) -> M,
    p: Palette,
) -> Element<'a, M>
where
    T: Copy + PartialEq,
    M: Clone + 'a,
{
    let buttons: Vec<Element<'a, M>> = options
        .iter()
        .map(|&(value, label)| {
            let kind = if value == current {
                ButtonKind::Primary
            } else {
                ButtonKind::Ghost
            };
            action(label, Some(message(value)), kind, p)
        })
        .collect();
    Row::with_children(buttons).spacing(8).into()
}

pub fn action<'a, M: Clone + 'a>(
    label: &str,
    message: Option<M>,
    kind: ButtonKind,
    p: Palette,
) -> Element<'a, M> {
    focus_button(p, text(label.to_owned()).size(13))
        .padding([5, 12])
        .on_press_maybe(message)
        .style(p.button(kind))
        .into()
}

pub fn switch<'a, M: 'a>(
    label: &'a str,
    value: bool,
    on_toggle: Option<impl Fn(bool) -> M + 'a>,
    p: Palette,
) -> Element<'a, M> {
    toggle(p, value)
        .label(label)
        .size(18)
        .text_size(13)
        .on_toggle_maybe(on_toggle)
        .into()
}

/// A single-line text field; `on_input` is omitted to render it read-only.
pub fn text_field<'a, M: Clone + 'a>(
    placeholder: &str,
    value: &str,
    on_input: Option<fn(String) -> M>,
    width: impl Into<Length>,
    p: Palette,
) -> Element<'a, M> {
    let mut input = text_input(placeholder, value)
        .size(13)
        .padding([6, 10])
        .width(width)
        .style(p.text_input());
    if let Some(on_input) = on_input {
        input = input.on_input(on_input);
    }
    input.into()
}

/// A title and explanation on the left, the control on the right.
pub fn setting_row<'a, M: 'a>(
    title: &'a str,
    detail: &'a str,
    control: impl Into<Element<'a, M>>,
    p: Palette,
) -> Element<'a, M> {
    row![
        column![
            text(title).size(14).color(p.text),
            text(detail).size(12).color(p.text_secondary),
        ]
        .spacing(2)
        .width(Length::Fill),
        container(control.into()),
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .into()
}

/// Scrolls a tab's content inside the page padding.
pub fn scroll_page<'a, M: 'a>(content: impl Into<Element<'a, M>>, p: Palette) -> Element<'a, M> {
    padded(ScrollPage::new(content), p)
}

/// [`scroll_page`] whose scrollable carries `id`, so focus reveal can scroll it.
pub fn scroll_page_with_id<'a, M: 'a>(
    id: Id,
    content: impl Into<Element<'a, M>>,
    p: Palette,
) -> Element<'a, M> {
    padded(ScrollPage::new(content).id(id), p)
}

fn padded<'a, M: 'a>(page: ScrollPage<'a, M>, p: Palette) -> Element<'a, M> {
    container(page.view(p)).padding(16).into()
}
