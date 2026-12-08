//! "Restart now?" dialog for settings that only take effect once the app starts again.
//!
//! Features never show it themselves: they call `AppCtx::request_restart` with the setting's
//! name and the shell shows one prompt over the page. Escape and the backdrop mean "Later".

use iced::keyboard::Key;
use iced::widget::{row, space, text};
use iced::{Element, Length};

use crate::kit::form;
use crate::kit::modal::{self, DismissSource, Modal, ModalSize};
use crate::theme::{ButtonKind, Palette};

pub const TITLE: &str = "Restart now?";

/// A pending restart request and the setting that asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartPrompt {
    reason: String,
}

impl RestartPrompt {
    /// `reason` names what changed, such as "Rounded window corners".
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn message(&self) -> String {
        format!("{} applies after Arcane Uplink restarts.", self.reason)
    }

    /// The message a key press maps to: Escape means Later.
    pub fn on_key<M>(key: &Key, on_later: M) -> Option<M> {
        modal::is_escape(key).then_some(on_later)
    }

    /// The dialog layered over `base`.
    pub fn view<'a, M: Clone + 'a>(
        &self,
        base: impl Into<Element<'a, M>>,
        on_restart: M,
        on_later: M,
        p: Palette,
    ) -> Element<'a, M> {
        self.modal(base, on_restart, on_later, p).view(p)
    }

    fn modal<'a, M: Clone + 'a>(
        &self,
        base: impl Into<Element<'a, M>>,
        on_restart: M,
        on_later: M,
        p: Palette,
    ) -> Modal<'a, M> {
        let footer = row![
            space().width(Length::Fill),
            form::action_button(p, "Later", ButtonKind::Ghost, Some(on_later.clone())),
            form::action_button(p, "Restart now", ButtonKind::Primary, Some(on_restart)),
        ]
        .spacing(8);
        Modal::new(base, text(self.message()).size(14).color(p.text), on_later)
            .title(TITLE)
            .footer(footer)
            .size(ModalSize::Narrow)
    }

    /// What a dismissal from `source` sends; every source means Later.
    pub fn dismissal<'a, M: Clone + 'a>(
        &self,
        source: DismissSource,
        on_restart: M,
        on_later: M,
    ) -> Option<M> {
        self.modal(space(), on_restart, on_later, Palette::default())
            .dismiss_message(source)
    }
}

#[cfg(test)]
mod tests {
    use iced::keyboard::key::Named;

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    enum Choice {
        Now,
        Later,
    }

    #[test]
    fn the_message_names_the_setting() {
        let prompt = RestartPrompt::new("Rounded window corners");
        assert_eq!(prompt.reason(), "Rounded window corners");
        assert_eq!(
            prompt.message(),
            "Rounded window corners applies after Arcane Uplink restarts."
        );
    }

    #[test]
    fn escape_means_later_and_other_keys_do_nothing() {
        assert_eq!(
            RestartPrompt::on_key(&Key::Named(Named::Escape), Choice::Later),
            Some(Choice::Later)
        );
        assert_eq!(
            RestartPrompt::on_key(&Key::Named(Named::Enter), Choice::Later),
            None
        );
    }

    #[test]
    fn the_backdrop_escape_and_close_button_mean_later() {
        let prompt = RestartPrompt::new("x");
        for source in [
            DismissSource::Escape,
            DismissSource::Scrim,
            DismissSource::CloseButton,
        ] {
            assert_eq!(
                prompt.dismissal(source, Choice::Now, Choice::Later),
                Some(Choice::Later)
            );
        }
    }

    #[test]
    fn the_dialog_builds() {
        let dialog: Element<'_, Choice> =
            RestartPrompt::new("x").view(space(), Choice::Now, Choice::Later, Palette::default());
        assert!(!dialog.as_widget().children().is_empty());
    }
}
