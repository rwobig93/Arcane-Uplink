//! The dialog that edits the pattern of an exclusion before it is stored.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::events::{EventKind, ExclusionList, ExclusionMatcher};

use super::detail::ExclusionTarget;
use super::types::pattern_problem;
use super::Message;
use crate::copy::event_kind_label;
use crate::kit::form;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::theme::{ButtonKind, Palette};

/// A pattern being edited for one exclusion target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludeDialog {
    pub target: ExclusionTarget,
    pub text: String,
    pub saving: bool,
}

impl ExcludeDialog {
    /// Starts with the generated pattern of the target's subject.
    pub fn new(target: ExclusionTarget) -> Self {
        let text = target.default_pattern().unwrap_or_default().to_owned();
        Self {
            target,
            text,
            saving: false,
        }
    }

    /// Why the text cannot be stored. Whether another entry already uses it is only known
    /// against the stored settings, which the save checks.
    pub fn problem(&self) -> Option<String> {
        pattern_problem(&ExclusionList::default(), None, &self.text)
    }

    pub fn can_save(&self) -> bool {
        !self.saving && self.problem().is_none()
    }

    /// Whether the pattern matches the subject of the event; `None` while the pattern is invalid.
    pub fn matches_event(&self) -> Option<bool> {
        let regex = ExclusionMatcher::compile_pattern(&self.text).ok()?;
        Some(
            self.target
                .subject()
                .is_some_and(|subject| regex.is_match(subject)),
        )
    }

    /// The dialog layered over `base`.
    pub fn view<'a>(&'a self, base: Element<'a, Message>, p: Palette) -> Element<'a, Message> {
        let problem = (!self.text.is_empty()).then(|| self.problem()).flatten();
        let mut body = column![
            text(format!(
                "Stop recording {} events whose {} matches this pattern. Existing events stay. \
                 You can edit or remove it on Event types.",
                event_kind_label(&self.target.kind),
                self.target.noun(),
            ))
            .size(13)
            .color(p.text),
            form::field(
                p,
                "Pattern",
                Some("A regular expression"),
                form::input(p, "Pattern", &self.text, Message::ExcludeInput)
                    .on_submit_maybe(self.can_save().then_some(Message::ExcludeSave)),
            ),
            form::error_slot(p, problem),
            self.preview(p),
        ]
        .spacing(10);
        if let Some(subject) = self.target.subject() {
            body = body.push(form::muted_text(p, format!("Matched against: {subject}")));
        }
        if self.target.kind == EventKind::SystemFileChanged {
            body = body.push(form::warning_text(
                p,
                "Excluding system file changes needs administrator approval.",
            ));
        }
        let footer = row![
            space().width(Length::Fill),
            form::action_button(p, "Cancel", ButtonKind::Ghost, Some(Message::ExcludeCancel)),
            form::action_button(
                p,
                if self.saving { "Saving..." } else { "Exclude" },
                ButtonKind::Primary,
                self.can_save().then_some(Message::ExcludeSave),
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        Modal::new(base, modal::body(p, body), Message::ExcludeCancel)
            .title("Exclude from events")
            .size(ModalSize::Standard)
            .footer(footer)
            .view(p)
    }

    fn preview<'a>(&self, p: Palette) -> Element<'a, Message> {
        match self.matches_event() {
            Some(true) => form::muted_text(p, "Matches this event: yes"),
            Some(false) => form::warning_text(
                p,
                "Matches this event: no. Events like this one will still be recorded.",
            ),
            None => form::muted_text(p, "Matches this event: unknown until the pattern is valid"),
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{field, Criticality, EventField, EventRecord};

    use super::*;

    fn dialog(path: &str) -> ExcludeDialog {
        let record = EventRecord {
            id: 1,
            ts_unix_ms: 0,
            kind: EventKind::SystemFileChanged,
            criticality: Criticality::Log,
            title: String::new(),
            summary: String::new(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: vec![EventField::new(field::FILE_PATH, path)],
            path: Some(path.into()),
        };
        ExcludeDialog::new(ExclusionTarget::from_record(&record).unwrap())
    }

    #[test]
    fn the_dialog_starts_with_a_pattern_that_matches_its_event() {
        let dialog = dialog("/etc/hosts");
        assert_eq!(dialog.text, "^/etc/hosts$");
        assert_eq!(dialog.matches_event(), Some(true));
        assert!(dialog.can_save());
    }

    #[test]
    fn an_edited_pattern_is_checked_live() {
        let mut dialog = dialog("/etc/hosts");
        dialog.text = "^/var/".into();
        assert_eq!(dialog.matches_event(), Some(false));
        dialog.text = "(".into();
        assert_eq!(dialog.matches_event(), None);
        assert!(dialog.problem().is_some());
        assert!(!dialog.can_save());
        dialog.text = String::new();
        assert!(!dialog.can_save());
        dialog.text = "a".repeat(513);
        assert!(!dialog.can_save());
    }

    #[test]
    fn a_dialog_in_flight_cannot_be_saved_again() {
        let mut dialog = dialog("/etc/hosts");
        dialog.saving = true;
        assert!(!dialog.can_save());
    }

    #[test]
    fn the_dialog_builds() {
        let dialog = dialog("/etc/hosts");
        let _ = dialog.view(iced::widget::space().into(), Palette::default());
    }
}
