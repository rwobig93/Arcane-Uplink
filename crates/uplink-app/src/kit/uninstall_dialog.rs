//! Dialog for an app's "Uninstall..." entry: the removal command to copy on Linux, the
//! confirmation before an uninstaller starts on Windows, or a note when there is nothing to open.

use iced::widget::text::Wrapping;
use iced::widget::{column, row, space, text};
use iced::{Element, Length};

use crate::kit::command_block::{self, CommandBlock, Copied};
use crate::kit::form;
use crate::kit::modal::{Modal, ModalSize};
use crate::platform::uninstall::{SettingsTarget, UninstallEntry};
use crate::theme::{ButtonKind, Palette};

#[derive(Debug, Clone)]
pub enum UninstallMessage {
    Block(usize, command_block::Message),
    /// Start the uninstaller or open the Settings page.
    Open,
    /// Open Installed apps after the app's own uninstaller failed.
    OpenInstalledApps,
    Close,
}

/// What the owner does after an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UninstallAction {
    None,
    /// Launch this entry on a blocking task, then close the dialog.
    Launch(UninstallEntry),
    Copied(Copied),
    Close,
}

#[derive(Debug)]
pub struct UninstallDialog {
    app: String,
    entry: UninstallEntry,
    blocks: Vec<CommandBlock>,
    /// A failure to show with the offer to open Installed apps instead.
    failure: Option<String>,
}

impl UninstallDialog {
    pub fn new(app: impl Into<String>, entry: UninstallEntry) -> Self {
        let blocks = match &entry {
            UninstallEntry::ShowCommand { commands, .. } => {
                commands.iter().map(CommandBlock::new).collect()
            }
            _ => Vec::new(),
        };
        Self {
            app: app.into(),
            entry,
            blocks,
            failure: None,
        }
    }

    pub fn entry(&self) -> &UninstallEntry {
        &self.entry
    }

    /// The uninstaller failed to start; the dialog stays and offers Installed apps.
    pub fn failed(&mut self, reason: impl Into<String>) {
        self.failure = Some(reason.into());
    }

    pub fn title(&self) -> String {
        match &self.entry {
            UninstallEntry::Run(_) => format!("Open the uninstaller for {}?", self.app),
            UninstallEntry::OpenSettings(_) => format!("Uninstall {}", self.app),
            UninstallEntry::ShowCommand { .. } => format!("Uninstall {}", self.app),
            UninstallEntry::NotAvailable { .. } => format!("Can't uninstall {}", self.app),
        }
    }

    pub fn update(&mut self, message: UninstallMessage) -> UninstallAction {
        match message {
            UninstallMessage::Block(index, message) => self
                .blocks
                .get_mut(index)
                .and_then(|block| block.update(message))
                .map_or(UninstallAction::None, UninstallAction::Copied),
            UninstallMessage::Open => match &self.entry {
                UninstallEntry::Run(_) | UninstallEntry::OpenSettings(_) => {
                    UninstallAction::Launch(self.entry.clone())
                }
                _ => UninstallAction::None,
            },
            UninstallMessage::OpenInstalledApps => {
                UninstallAction::Launch(UninstallEntry::OpenSettings(SettingsTarget::InstalledApps))
            }
            UninstallMessage::Close => UninstallAction::Close,
        }
    }

    /// The line above the buttons.
    pub fn explanation(&self) -> String {
        match &self.entry {
            UninstallEntry::Run(command) => format!(
                "{}'s own uninstaller opens. It may remove the app straight away, and it asks for administrator approval itself if it needs it\n\nProgram: {}",
                self.app, command.program
            ),
            UninstallEntry::OpenSettings(SettingsTarget::InstalledApps) => {
                "Windows Settings opens on Installed apps. Find the app there and choose Uninstall"
                    .to_owned()
            }
            UninstallEntry::OpenSettings(SettingsTarget::PackagedApp { .. }) => {
                format!("Windows Settings opens on the page of {}", self.app)
            }
            UninstallEntry::ShowCommand { note, .. } => {
                let mut line = "Run this in a terminal to remove it".to_owned();
                if !note.is_empty() {
                    line.push_str(". ");
                    line.push_str(note);
                }
                line
            }
            UninstallEntry::NotAvailable { reason } => reason.clone(),
        }
    }

    pub fn body<'a>(&'a self, p: Palette) -> Element<'a, UninstallMessage> {
        let explanation = text(self.explanation())
            .size(14)
            .color(p.text)
            .wrapping(Wrapping::WordOrGlyph);
        let mut body = column![explanation].spacing(12);
        for (index, block) in self.blocks.iter().enumerate() {
            body = body.push(
                block
                    .view(p)
                    .map(move |message| UninstallMessage::Block(index, message)),
            );
        }
        if let Some(failure) = &self.failure {
            body = body.push(text(failure.clone()).size(13).color(p.danger));
        }
        body.into()
    }

    pub fn footer<'a>(&self, p: Palette) -> Element<'a, UninstallMessage> {
        let mut footer = row![space().width(Length::Fill)].spacing(8);
        let close_label = match &self.entry {
            UninstallEntry::ShowCommand { .. } | UninstallEntry::NotAvailable { .. } => "Close",
            _ => "Cancel",
        };
        footer = footer.push(form::action_button(
            p,
            close_label,
            ButtonKind::Ghost,
            Some(UninstallMessage::Close),
        ));
        if self.failure.is_some() {
            footer = footer.push(form::action_button(
                p,
                "Open Installed apps",
                ButtonKind::Primary,
                Some(UninstallMessage::OpenInstalledApps),
            ));
        } else {
            match &self.entry {
                UninstallEntry::Run(_) => {
                    footer = footer.push(form::action_button(
                        p,
                        "Open uninstaller",
                        ButtonKind::Primary,
                        Some(UninstallMessage::Open),
                    ));
                }
                UninstallEntry::OpenSettings(_) => {
                    footer = footer.push(form::action_button(
                        p,
                        "Open Settings",
                        ButtonKind::Primary,
                        Some(UninstallMessage::Open),
                    ));
                }
                _ => {}
            }
        }
        footer.into()
    }

    /// The dialog layered over `base`; every dismissal closes it.
    pub fn view<'a>(
        &'a self,
        p: Palette,
        base: impl Into<Element<'a, UninstallMessage>>,
    ) -> Element<'a, UninstallMessage> {
        Modal::new(base, self.body(p), UninstallMessage::Close)
            .title(self.title())
            .footer(self.footer(p))
            .size(ModalSize::Standard)
            .view(p)
    }
}

#[cfg(test)]
mod tests {
    use iced::widget::space;

    use super::*;
    use crate::platform::uninstall::UninstallCommand;

    fn run_entry() -> UninstallEntry {
        UninstallEntry::Run(UninstallCommand {
            program: r"C:\x\unins.exe".into(),
            arguments: "/S".into(),
        })
    }

    #[test]
    fn a_run_entry_confirms_before_launching() {
        let mut dialog = UninstallDialog::new("Firefox", run_entry());
        assert_eq!(dialog.title(), "Open the uninstaller for Firefox?");
        assert_eq!(
            dialog.update(UninstallMessage::Open),
            UninstallAction::Launch(run_entry())
        );
        assert_eq!(
            dialog.update(UninstallMessage::Close),
            UninstallAction::Close
        );
    }

    #[test]
    fn the_confirmation_shows_the_full_program_path() {
        let dialog = UninstallDialog::new("Firefox", run_entry());
        assert!(dialog.explanation().contains(r"C:\x\unins.exe"));
    }

    #[test]
    fn a_failed_uninstaller_offers_installed_apps_explicitly() {
        let mut dialog = UninstallDialog::new("Firefox", run_entry());
        dialog.failed("The uninstaller did not start");
        assert_eq!(
            dialog.update(UninstallMessage::OpenInstalledApps),
            UninstallAction::Launch(UninstallEntry::OpenSettings(SettingsTarget::InstalledApps))
        );
    }

    #[test]
    fn commands_are_shown_copyable_and_never_launched() {
        let entry = UninstallEntry::ShowCommand {
            commands: vec!["sudo apt remove vim".into()],
            note: String::new(),
        };
        let mut dialog = UninstallDialog::new("Vim", entry);
        assert_eq!(dialog.update(UninstallMessage::Open), UninstallAction::None);
        assert_eq!(
            dialog.update(UninstallMessage::Block(0, command_block::Message::Copy)),
            UninstallAction::Copied(Copied("sudo apt remove vim".into()))
        );
        assert!(dialog.explanation().starts_with("Run this in a terminal"));
    }

    #[test]
    fn every_entry_builds_a_dialog() {
        let entries = [
            run_entry(),
            UninstallEntry::OpenSettings(SettingsTarget::InstalledApps),
            UninstallEntry::ShowCommand {
                commands: vec!["rm x".into()],
                note: "Also remove its desktop entry if you created one".into(),
            },
            UninstallEntry::NotAvailable {
                reason: "Windows manages this component".into(),
            },
        ];
        for entry in entries {
            let dialog = UninstallDialog::new("App", entry);
            let view = dialog.view(Palette::default(), space());
            assert!(!view.as_widget().children().is_empty());
        }
    }
}
