//! Kit component: a shell or PowerShell command the user can select and copy.
//!
//! The command sits in a read-only `text_editor`, the only iced 0.14 text widget that allows
//! selection without accepting input (a `text_input` without `on_input` is disabled). Every
//! editing action is dropped, so Ctrl+C on a selection still works through the editor while typing,
//! cut and paste change nothing. A Copy button puts the whole command on the clipboard.
//!
//! The owner keeps a [`CommandBlock`] in its state, routes [`Message`] into
//! [`CommandBlock::update`] and, when that returns [`Copied`], writes it with [`Copied::write`] and
//! shows [`Copied::toast`].

use std::fmt;

use iced::widget::text::Wrapping;
use iced::widget::{container, row, text, text_editor};
use iced::{Alignment, Background, Border, Element, Font, Length, Padding, Task, Theme};

use super::focus_button::focus_button;
use super::toast::ToastOptions;
use crate::theme::color::with_alpha;
use crate::theme::{ButtonKind, Palette};

/// Toast text shown after a copy.
const COPIED_LABEL: &str = "Copied";
const COPIED_TOAST: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone)]
pub enum Message {
    Edit(text_editor::Action),
    Copy,
}

/// A copy request: the exact command text for the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copied(pub String);

impl Copied {
    /// The clipboard write for this copy.
    pub fn write<M: 'static>(&self) -> Task<M> {
        iced::clipboard::write(self.0.clone())
    }

    /// A short confirmation toast.
    pub fn toast(&self) -> ToastOptions {
        ToastOptions::success(COPIED_LABEL).duration(Some(COPIED_TOAST))
    }
}

pub struct CommandBlock {
    command: String,
    content: text_editor::Content,
}

impl fmt::Debug for CommandBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandBlock")
            .field("command", &self.command)
            .finish()
    }
}

impl CommandBlock {
    pub fn new(command: impl Into<String>) -> Self {
        let command = command.into();
        Self {
            content: text_editor::Content::with_text(&command),
            command,
        }
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    /// Applies selection and cursor movement; edits are ignored. `Some` when Copy was pressed.
    pub fn update(&mut self, message: Message) -> Option<Copied> {
        match message {
            Message::Edit(action) => {
                if !action.is_edit() {
                    self.content.perform(action);
                }
                None
            }
            Message::Copy => Some(Copied(self.command.clone())),
        }
    }

    pub fn view<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let editor = text_editor(&self.content)
            .on_action(Message::Edit)
            .font(Font::MONOSPACE)
            .size(13)
            .padding(Padding::from([6, 10]))
            .wrapping(Wrapping::WordOrGlyph)
            .style(editor_style(p));
        let copy = focus_button(p, text("Copy").size(12))
            .padding([5, 12])
            .style(p.button(ButtonKind::Ghost))
            .on_press(Message::Copy);
        row![container(editor).width(Length::Fill), copy]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    }
}

fn editor_style(p: Palette) -> impl Fn(&Theme, text_editor::Status) -> text_editor::Style {
    move |_, status| {
        let edge = match status {
            text_editor::Status::Focused { .. } => p.focus_ring,
            text_editor::Status::Hovered => p.border_strong,
            _ => p.border,
        };
        text_editor::Style {
            background: Background::Color(p.panel),
            border: Border {
                color: edge,
                width: 1.0,
                radius: 6.0.into(),
            },
            placeholder: p.text_muted,
            value: p.text,
            selection: with_alpha(p.accent, 0.4),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::text_editor::{Action, Edit};

    use crate::kit::toast::ToastKind;

    #[test]
    fn copy_yields_the_exact_command() {
        let mut block = CommandBlock::new("sudo systemctl enable --now arcane-uplink-agent");
        let copied = block.update(Message::Copy).expect("copy");
        assert_eq!(
            copied,
            Copied("sudo systemctl enable --now arcane-uplink-agent".into())
        );
        let task: Task<()> = copied.write();
        assert_eq!(task.units(), 1);
        assert_eq!(copied.toast().message, COPIED_LABEL);
        assert_eq!(copied.toast().kind, ToastKind::Success);
    }

    #[test]
    fn edits_are_ignored_and_selection_is_kept() {
        let mut block = CommandBlock::new("Start-Service ArcaneUplinkAgent");
        assert!(block.update(Message::Edit(Action::SelectAll)).is_none());
        assert_eq!(
            block.content.selection().as_deref(),
            Some("Start-Service ArcaneUplinkAgent")
        );
        block.update(Message::Edit(Action::Edit(Edit::Insert('x'))));
        block.update(Message::Edit(Action::Edit(Edit::Delete)));
        assert_eq!(block.content.text().trim_end(), block.command());
    }
}
