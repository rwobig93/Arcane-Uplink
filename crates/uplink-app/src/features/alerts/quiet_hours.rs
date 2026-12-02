//! Quiet hours editor bound to the shared `QuietHours` window.

use iced::widget::{column, row};
use iced::{Alignment, Element, Length};
use uplink_proto::schedule::QuietHours;

use super::channel_form::error_block;
use super::client::Failure;
use super::Message;
use crate::kit::form::{action_button, field, input, muted_text};
use time::OffsetDateTime;

use crate::format::quiet_hours::{minute_of_day, minutes_to_time_input};
use crate::format::time::LocalOffset;
use crate::kit::panel::Panel;
use crate::theme::{ButtonKind, Palette};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuietHoursEdit {
    Enabled(bool),
    Start(String),
    End(String),
}

/// `HH:MM` (or `H:MM`) as a minute of the day; `None` for anything else, so a half-typed time
/// is flagged rather than read as midnight.
pub fn parse_time(text: &str) -> Option<u16> {
    let (hours, minutes) = text.trim().split_once(':')?;
    if minutes.len() != 2 || hours.is_empty() || hours.len() > 2 {
        return None;
    }
    let hours = hours.parse::<u16>().ok()?;
    let minutes = minutes.parse::<u16>().ok()?;
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

/// The machine's local minute of the day, the clock the agent applies quiet hours in.
fn local_minute_of_day() -> u16 {
    let now = OffsetDateTime::now_utc().to_offset(LocalOffset::current());
    minute_of_day(now.hour(), now.minute())
}

#[derive(Debug, Clone)]
pub struct QuietHoursForm {
    value: QuietHours,
    start_text: String,
    end_text: String,
    pub saving: bool,
    pub saved: bool,
    pub error: Option<Failure>,
}

impl QuietHoursForm {
    pub fn new(value: QuietHours) -> Self {
        Self {
            start_text: minutes_to_time_input(i32::from(value.start_minute_of_day)),
            end_text: minutes_to_time_input(i32::from(value.end_minute_of_day)),
            value,
            saving: false,
            saved: false,
            error: None,
        }
    }

    /// Replaces the form with the agent's current window, unless the user is mid-edit.
    pub fn reset_to(&mut self, value: QuietHours) {
        if !self.saving {
            *self = Self::new(value);
        }
    }

    pub fn apply(&mut self, edit: QuietHoursEdit) {
        self.saved = false;
        match edit {
            QuietHoursEdit::Enabled(enabled) => self.value.enabled = enabled,
            QuietHoursEdit::Start(text) => {
                if let Some(minutes) = parse_time(&text) {
                    self.value.start_minute_of_day = minutes;
                }
                self.start_text = text;
            }
            QuietHoursEdit::End(text) => {
                if let Some(minutes) = parse_time(&text) {
                    self.value.end_minute_of_day = minutes;
                }
                self.end_text = text;
            }
        }
    }

    pub fn start_is_valid(&self) -> bool {
        parse_time(&self.start_text).is_some()
    }

    pub fn end_is_valid(&self) -> bool {
        parse_time(&self.end_text).is_some()
    }

    /// The window to save, or `None` while either time is not a valid `HH:MM`.
    pub fn to_value(&self) -> Option<QuietHours> {
        (self.start_is_valid() && self.end_is_valid() && self.value.is_valid())
            .then_some(self.value)
    }

    pub fn summary(&self) -> String {
        let QuietHours {
            enabled,
            start_minute_of_day: start,
            end_minute_of_day: end,
        } = self.value;
        if !enabled {
            "Quiet hours are disabled - notifications are never suppressed by time of day."
                .to_owned()
        } else if start == end {
            "Start and end are the same, so no time is quiet and notifications are never \
             suppressed."
                .to_owned()
        } else {
            let wraps = if start > end { " (overnight)" } else { "" };
            format!(
                "Notifications are suppressed every day from {} to {}{wraps}, in the agent's \
                 local time.",
                minutes_to_time_input(i32::from(start)),
                minutes_to_time_input(i32::from(end)),
            )
        }
    }

    /// Whether the window is in effect at `minute_of_day`; `None` when no time is quiet.
    pub fn active_now_line(&self, minute_of_day: u16) -> Option<&'static str> {
        let QuietHours {
            enabled,
            start_minute_of_day: start,
            end_minute_of_day: end,
        } = self.value;
        if !enabled || start == end {
            None
        } else if self.value.contains(minute_of_day) {
            Some("Active right now - notifications are being suppressed.")
        } else {
            Some("Not active right now.")
        }
    }

    pub fn view<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let time_field =
            |label: &'static str, text: &str, valid: bool, edit: fn(String) -> QuietHoursEdit| {
                let mut stack = column![field(
                    p,
                    label,
                    None,
                    input(p, "HH:MM", text, move |v| Message::QuietHours(edit(v))).width(110)
                )]
                .spacing(2);
                if !valid {
                    stack = stack.push(crate::kit::form::error_text(
                        p,
                        "Use the 24-hour HH:MM format.",
                    ));
                }
                stack
            };
        let mut body = column![
            row![
                crate::kit::form::switch(p, "Enabled", self.value.enabled, |v| {
                    Message::QuietHours(QuietHoursEdit::Enabled(v))
                }),
                time_field(
                    "Start",
                    &self.start_text,
                    self.start_is_valid(),
                    QuietHoursEdit::Start
                ),
                time_field(
                    "End",
                    &self.end_text,
                    self.end_is_valid(),
                    QuietHoursEdit::End
                ),
            ]
            .spacing(24)
            .align_y(Alignment::Start),
            muted_text(p, self.summary()),
        ]
        .spacing(12);
        if let Some(line) = self.active_now_line(local_minute_of_day()) {
            body = body.push(muted_text(p, line));
        }
        if let Some(error) = &self.error {
            body = body.push(error_block(p, error));
        }
        let label = if self.saving {
            "Saving..."
        } else {
            "Save quiet hours"
        };
        let mut actions = row![action_button(
            p,
            label,
            ButtonKind::Primary,
            (!self.saving && self.to_value().is_some()).then_some(Message::SaveQuietHours)
        )]
        .spacing(12)
        .align_y(Alignment::Center);
        if self.saved {
            actions = actions.push(muted_text(p, "Saved."));
        }
        body = body.push(actions);
        Panel::new(body)
            .title("Quiet hours")
            .width(Length::Fill)
            .view(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(enabled: bool, start: u16, end: u16) -> QuietHours {
        QuietHours {
            enabled,
            start_minute_of_day: start,
            end_minute_of_day: end,
        }
    }

    #[test]
    fn times_parse_strictly() {
        assert_eq!(parse_time("22:00"), Some(1320));
        assert_eq!(parse_time("7:05"), Some(425));
        assert_eq!(parse_time(" 23:59 "), Some(1439));
        for bad in [
            "", "24:00", "12:60", "12:5", "1200", "ab:cd", "-1:00", "123:00",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_form_starts_from_the_agents_window() {
        let form = QuietHoursForm::new(window(true, 1320, 420));
        assert_eq!(form.start_text, "22:00");
        assert_eq!(form.end_text, "07:00");
        assert_eq!(form.to_value(), Some(window(true, 1320, 420)));
    }

    #[test]
    fn a_half_typed_time_blocks_saving_and_keeps_the_last_good_value() {
        let mut form = QuietHoursForm::new(window(true, 60, 120));
        form.apply(QuietHoursEdit::Start("2".into()));
        assert!(!form.start_is_valid());
        assert_eq!(form.to_value(), None);
        form.apply(QuietHoursEdit::Start("02:30".into()));
        assert_eq!(form.to_value(), Some(window(true, 150, 120)));
    }

    #[test]
    fn editing_clears_the_saved_marker() {
        let mut form = QuietHoursForm::new(window(false, 0, 0));
        form.saved = true;
        form.apply(QuietHoursEdit::Enabled(true));
        assert!(!form.saved);
        assert_eq!(form.to_value(), Some(window(true, 0, 0)));
    }

    #[test]
    fn the_summary_describes_each_state() {
        assert!(QuietHoursForm::new(window(false, 60, 120))
            .summary()
            .contains("disabled"));
        assert!(QuietHoursForm::new(window(true, 60, 60))
            .summary()
            .contains("never suppressed"));
        let overnight = QuietHoursForm::new(window(true, 1320, 420)).summary();
        assert!(overnight.contains("22:00 to 07:00") && overnight.contains("overnight"));
    }

    #[test]
    fn active_now_line_follows_the_window() {
        let form = QuietHoursForm::new(window(true, 22 * 60, 7 * 60));
        assert!(form.active_now_line(23 * 60).unwrap().starts_with("Active"));
        assert_eq!(form.active_now_line(12 * 60), Some("Not active right now."));
        assert_eq!(
            QuietHoursForm::new(window(false, 0, 60)).active_now_line(30),
            None
        );
        assert_eq!(
            QuietHoursForm::new(window(true, 60, 60)).active_now_line(60),
            None
        );
    }
}
