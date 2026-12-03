//! CSV and JSON export buttons plus the native save step.
//!
//! The owner builds the [`ExportTable`] when a button is pressed and hands it to
//! [`save_export`] through `Task::perform`; the resulting [`ExportOutcome`] converts to a toast.

use std::path::PathBuf;

use iced::widget::{row, text, Row};
use iced::{Alignment, Element};

use super::badge::Tone;
use super::focus_button::focus_button;
use super::icon::Icon;
use super::toast::ToastOptions;
use crate::format::{ExportFormat, ExportTable};
use crate::theme::{ButtonKind, Palette};

pub struct ExportButtons<'a, M> {
    palette: Palette,
    on_export: Box<dyn Fn(ExportFormat) -> M + 'a>,
    enabled: bool,
}

impl<'a, M: Clone + 'a> ExportButtons<'a, M> {
    pub fn new(palette: Palette, on_export: impl Fn(ExportFormat) -> M + 'a) -> Self {
        Self {
            palette,
            on_export: Box::new(on_export),
            enabled: true,
        }
    }

    /// Disabled buttons do not emit; use while there is nothing to export.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn view(self) -> Element<'a, M> {
        let buttons = ExportFormat::ALL.into_iter().map(|format| {
            let label = row![
                Icon::Download.view(12.0, self.palette.text_secondary),
                text(format.label()).size(12)
            ]
            .spacing(5)
            .align_y(Alignment::Center);
            focus_button(self.palette, label)
                .padding([3, 10])
                .style(self.palette.button(ButtonKind::Ghost))
                .on_press_maybe(self.enabled.then(|| (self.on_export)(format)))
                .into()
        });
        Row::with_children(buttons).spacing(4).into()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExportOutcome {
    Saved(PathBuf),
    /// The user dismissed the save dialog.
    Cancelled,
    Failed(String),
}

impl ExportOutcome {
    /// Toast for the outcome; a cancelled dialog shows nothing.
    pub fn toast(&self) -> Option<ToastOptions> {
        match self {
            Self::Saved(path) => Some(
                ToastOptions::new(format!("Saved to {}", path.display()))
                    .title("Export saved")
                    .tone(Tone::Success),
            ),
            Self::Cancelled => None,
            Self::Failed(reason) => Some(
                ToastOptions::new(format!(
                    "Could not save the file. {reason}. Choose another location and try again."
                ))
                .title("Export failed")
                .tone(Tone::Danger)
                .duration(None),
            ),
        }
    }
}

/// Asks where to save, then writes the rendered table.
pub async fn save_export(
    table: ExportTable,
    base_name: String,
    format: ExportFormat,
) -> ExportOutcome {
    let bytes = table.render(format);
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Save as")
        .set_file_name(format.file_name(&base_name))
        .add_filter(format.label(), &[format.extension()]);
    let Some(handle) = dialog.save_file().await else {
        return ExportOutcome::Cancelled;
    };
    match handle.write(&bytes).await {
        Ok(()) => ExportOutcome::Saved(handle.path().to_path_buf()),
        Err(err) => ExportOutcome::Failed(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_export_shows_no_toast() {
        assert_eq!(ExportOutcome::Cancelled.toast(), None);
    }

    #[test]
    fn saved_export_toasts_success_with_the_path() {
        let toast = ExportOutcome::Saved(PathBuf::from("a.csv"))
            .toast()
            .unwrap();
        assert_eq!(toast.tone, Tone::Success);
        assert_eq!(toast.message, "Saved to a.csv");
    }

    #[test]
    fn failed_export_toasts_danger_and_stays_until_dismissed() {
        let toast = ExportOutcome::Failed("disk full".into()).toast().unwrap();
        assert_eq!(toast.tone, Tone::Danger);
        assert_eq!(toast.duration, None);
    }
}
