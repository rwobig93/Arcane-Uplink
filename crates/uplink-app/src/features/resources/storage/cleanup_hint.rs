//! "How to clean this up": the safety note of a well-known location, its hint and, when a tool
//! does the job, the command to copy. Shown inline for the selected category and as a dialog from
//! the row menus.

use iced::widget::{column, row, space, text};
use iced::{Element, Length};
use uplink_osops::attribution::{KnownLocation, Safety};

use crate::kit::command_block::{self, CommandBlock, Copied};
use crate::kit::form;
use crate::theme::{ButtonKind, Palette};

/// How a location can be cleaned, in the words the views use.
pub fn safety_label(safety: Safety, windows: bool) -> &'static str {
    match safety {
        Safety::SafeToClear => "Safe to clear",
        Safety::UseTool { .. } => "Use a tool",
        Safety::ManagedBySystem if windows => "Managed by Windows",
        Safety::ManagedBySystem => "Managed by Linux",
        Safety::Personal => "Personal",
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Block(command_block::Message),
    Close,
}

#[derive(Debug)]
pub struct CleanupHint {
    title: String,
    safety: &'static str,
    hint: String,
    command: Option<CommandBlock>,
}

impl CleanupHint {
    pub fn new(title: impl Into<String>, known: &KnownLocation, windows: bool) -> Self {
        let command = match known.safety {
            Safety::UseTool {
                command: Some(command),
            } => Some(CommandBlock::new(command)),
            _ => None,
        };
        Self {
            title: title.into(),
            safety: safety_label(known.safety, windows),
            hint: known.hint.to_owned(),
            command,
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn safety(&self) -> &'static str {
        self.safety
    }

    pub fn hint(&self) -> &str {
        &self.hint
    }

    pub fn command(&self) -> Option<&str> {
        self.command.as_ref().map(CommandBlock::command)
    }

    /// Whether there is anything to say beyond the safety label.
    pub fn has_advice(&self) -> bool {
        !self.hint.is_empty() || self.command.is_some()
    }

    /// `Some` when Copy was pressed.
    pub fn update(&mut self, message: Message) -> Option<Copied> {
        match (message, self.command.as_mut()) {
            (Message::Block(message), Some(block)) => block.update(message),
            _ => None,
        }
    }

    pub fn body<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let mut body = column![text(self.safety).size(13).color(p.text_secondary)].spacing(8);
        if !self.hint.is_empty() {
            body = body.push(text(self.hint.as_str()).size(14).color(p.text));
        }
        if let Some(block) = &self.command {
            body = body.push(block.view(p).map(Message::Block));
        }
        body.into()
    }

    pub fn footer<'a>(&self, p: Palette) -> Element<'a, Message> {
        row![
            space().width(Length::Fill),
            form::action_button(p, "Close", ButtonKind::Primary, Some(Message::Close)),
        ]
        .into()
    }
}

#[cfg(test)]
mod tests {
    use uplink_osops::attribution::{Category, KnownLocation};

    use super::*;

    fn known(safety: Safety, hint: &'static str) -> KnownLocation {
        KnownLocation {
            pattern: "/x".into(),
            category: Category::Cache,
            safety,
            label: "X",
            hint,
        }
    }

    #[test]
    fn a_tool_with_a_command_offers_it_to_copy() {
        let hint = CleanupHint::new(
            "Docker",
            &known(
                Safety::UseTool {
                    command: Some("docker system prune"),
                },
                "Removes unused images",
            ),
            false,
        );
        assert_eq!(hint.safety(), "Use a tool");
        assert_eq!(hint.command(), Some("docker system prune"));
        assert!(hint.has_advice());
    }

    #[test]
    fn labels_follow_the_operating_system() {
        assert_eq!(
            safety_label(Safety::ManagedBySystem, true),
            "Managed by Windows"
        );
        assert_eq!(
            safety_label(Safety::ManagedBySystem, false),
            "Managed by Linux"
        );
        assert_eq!(safety_label(Safety::SafeToClear, true), "Safe to clear");
        assert_eq!(safety_label(Safety::Personal, false), "Personal");
    }

    #[test]
    fn a_location_without_words_has_no_advice() {
        let hint = CleanupHint::new("Temp", &known(Safety::SafeToClear, ""), true);
        assert!(!hint.has_advice());
        assert!(hint.command().is_none());
    }
}
