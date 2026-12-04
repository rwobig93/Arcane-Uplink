//! One paste-friendly field for a latitude and longitude pair, with a "How to get coordinates"
//! help dialog.
//!
//! The owner keeps a [`CoordinateInput`] in its state, feeds [`CoordinateInput::view`] its own
//! messages and parses the text with the feature's pair parser, storing a failure through
//! [`CoordinateInput::set_error`]. The dialog is layered over the owner's page with
//! [`help_modal`] while [`CoordinateInput::help_open`] is set.

use iced::widget::{column, row, text, text_input};
use iced::{Alignment, Element};

use crate::kit::form;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::theme::{ButtonKind, Palette};

pub const PLACEHOLDER: &str = "Paste or type coordinates, for example 27.447334, -41.846271";

/// The steps the help dialog walks through, in order.
pub const HELP_STEPS: [&str; 4] = [
    "Open maps.google.com.",
    "Right-click the spot.",
    "The coordinates appear at the top of the menu.",
    "Click them to copy, then paste above.",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoordinateInput {
    pub text: String,
    pub error: Option<String>,
    pub help_open: bool,
}

impl CoordinateInput {
    /// Replaces the text and clears a stale error.
    pub fn set_text(&mut self, text: String) {
        self.text = text;
        self.error = None;
    }

    pub fn set_error(&mut self, error: Option<String>) {
        self.error = error;
    }

    pub fn open_help(&mut self) {
        self.help_open = true;
    }

    pub fn close_help(&mut self) {
        self.help_open = false;
    }

    /// The input, a ghost help button and the inline error line.
    pub fn view<'a, M: Clone + 'a>(
        &'a self,
        p: Palette,
        on_change: impl Fn(String) -> M + 'a,
        on_submit: M,
        on_help: M,
    ) -> Element<'a, M> {
        let input = text_input(PLACEHOLDER, &self.text)
            .on_input(on_change)
            .on_submit(on_submit)
            .size(13)
            .padding([6, 10])
            .style(p.text_input());
        let help = form::small_button(
            p,
            "How to get coordinates",
            ButtonKind::Ghost,
            Some(on_help),
        );
        let mut layout =
            column![row![input, help].spacing(8).align_y(Alignment::Center)].spacing(6);
        if let Some(error) = &self.error {
            layout = layout.push(text(error.as_str()).size(12).color(p.danger));
        }
        layout.into()
    }
}

/// The help dialog over `page`; `on_close` is sent for every dismissal and the Done button.
pub fn help_modal<'a, M: Clone + 'a>(
    page: impl Into<Element<'a, M>>,
    p: Palette,
    on_close: M,
) -> Element<'a, M> {
    let steps =
        HELP_STEPS
            .iter()
            .enumerate()
            .fold(column![].spacing(10), |steps, (index, step)| {
                steps.push(
                    row![
                        text(format!("{}.", index + 1))
                            .size(13)
                            .color(p.accent)
                            .width(20),
                        text(*step).size(13).color(p.text_secondary),
                    ]
                    .spacing(6),
                )
            });
    Modal::new(page, modal::body(p, steps), on_close.clone())
        .size(ModalSize::Narrow)
        .title("How to get coordinates")
        .footer(form::action_button(
            p,
            "Done",
            ButtonKind::Primary,
            Some(on_close),
        ))
        .view(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::space;

    #[derive(Debug, Clone, PartialEq)]
    enum Msg {
        Change(String),
        Submit,
        Help,
        Close,
    }

    #[test]
    fn editing_clears_the_error() {
        let mut input = CoordinateInput::default();
        input.set_error(Some("bad".into()));
        input.set_text("1, 2".into());
        assert_eq!(input.text, "1, 2");
        assert!(input.error.is_none());
    }

    #[test]
    fn help_toggles() {
        let mut input = CoordinateInput::default();
        input.open_help();
        assert!(input.help_open);
        input.close_help();
        assert!(!input.help_open);
    }

    #[test]
    fn views_build_with_and_without_error() {
        let p = Palette::default();
        let mut input = CoordinateInput::default();
        let _ = input.view(p, Msg::Change, Msg::Submit, Msg::Help);
        input.set_error(Some("bad".into()));
        let _ = input.view(p, Msg::Change, Msg::Submit, Msg::Help);
        let _ = help_modal(space(), p, Msg::Close);
    }
}
