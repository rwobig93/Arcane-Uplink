//! Snooze dialog: pick a caller-supplied preset or enter a custom duration.
//!
//! The owner keeps a [`SnoozeDraft`] in its state, forwards [`SnoozeMessage`] to
//! [`SnoozeDraft::update`] and reads the result through [`SnoozeDraft::until_unix_ms`] when the
//! user confirms. The upper bound is a parameter and an over-long custom duration is rejected,
//! never clamped.

use std::fmt;
use std::rc::Rc;

use iced::widget::{column, pick_list, row, space, text, text_input};
use iced::{Alignment, Element, Length};

use crate::kit::form;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::theme::{ButtonKind, Palette};

const MS_PER_MINUTE: u64 = 60_000;
const MS_PER_HOUR: u64 = 60 * MS_PER_MINUTE;
const MS_PER_DAY: u64 = 24 * MS_PER_HOUR;

/// A ready-made duration offered in the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnoozeOption {
    pub label: String,
    pub millis: u64,
}

impl SnoozeOption {
    pub fn new(label: impl Into<String>, millis: u64) -> Self {
        Self {
            label: label.into(),
            millis,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnoozeUnit {
    #[default]
    Minutes,
    Hours,
    Days,
}

impl SnoozeUnit {
    pub const ALL: [SnoozeUnit; 3] = [SnoozeUnit::Minutes, SnoozeUnit::Hours, SnoozeUnit::Days];

    fn millis(self) -> u64 {
        match self {
            SnoozeUnit::Minutes => MS_PER_MINUTE,
            SnoozeUnit::Hours => MS_PER_HOUR,
            SnoozeUnit::Days => MS_PER_DAY,
        }
    }
}

impl fmt::Display for SnoozeUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SnoozeUnit::Minutes => "minutes",
            SnoozeUnit::Hours => "hours",
            SnoozeUnit::Days => "days",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeChoice {
    Preset(usize),
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnoozeMessage {
    Choose(SnoozeChoice),
    Amount(String),
    Unit(SnoozeUnit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeError {
    Empty,
    NotWhole,
    Zero,
    TooLong { max_days: u32 },
}

impl SnoozeError {
    pub fn message(&self) -> String {
        match self {
            SnoozeError::Empty => "Enter how long to snooze".to_owned(),
            SnoozeError::NotWhole => "Use a whole number, for example 30".to_owned(),
            SnoozeError::Zero => "The duration must be at least 1".to_owned(),
            SnoozeError::TooLong { max_days } => {
                format!("Snooze for at most {max_days} days")
            }
        }
    }
}

/// Parses a custom amount into milliseconds. Only plain digits are accepted and the result may be
/// at most `max_days` days.
pub fn parse_custom(amount: &str, unit: SnoozeUnit, max_days: u32) -> Result<u64, SnoozeError> {
    let amount = amount.trim();
    if amount.is_empty() {
        return Err(SnoozeError::Empty);
    }
    if !amount.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SnoozeError::NotWhole);
    }
    let too_long = SnoozeError::TooLong { max_days };
    // Digits only, so a parse failure means the value does not fit in u64.
    let count: u64 = amount.parse().map_err(|_| too_long)?;
    if count == 0 {
        return Err(SnoozeError::Zero);
    }
    let millis = count.checked_mul(unit.millis()).ok_or(too_long)?;
    if millis > u64::from(max_days) * MS_PER_DAY {
        return Err(too_long);
    }
    Ok(millis)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnoozeDraft {
    pub choice: SnoozeChoice,
    pub amount: String,
    pub unit: SnoozeUnit,
}

impl Default for SnoozeDraft {
    fn default() -> Self {
        Self {
            choice: SnoozeChoice::Preset(0),
            amount: String::new(),
            unit: SnoozeUnit::Minutes,
        }
    }
}

impl SnoozeDraft {
    pub fn update(&mut self, message: SnoozeMessage) {
        match message {
            SnoozeMessage::Choose(choice) => self.choice = choice,
            SnoozeMessage::Amount(amount) => {
                self.amount = amount;
                self.choice = SnoozeChoice::Custom;
            }
            SnoozeMessage::Unit(unit) => {
                self.unit = unit;
                self.choice = SnoozeChoice::Custom;
            }
        }
    }

    pub fn duration_millis(
        &self,
        presets: &[SnoozeOption],
        max_days: u32,
    ) -> Result<u64, SnoozeError> {
        match self.choice {
            SnoozeChoice::Preset(index) => presets
                .get(index)
                .map(|option| option.millis)
                .ok_or(SnoozeError::Empty),
            SnoozeChoice::Custom => parse_custom(&self.amount, self.unit, max_days),
        }
    }

    pub fn until_unix_ms(
        &self,
        presets: &[SnoozeOption],
        max_days: u32,
        now_unix_ms: i64,
    ) -> Result<i64, SnoozeError> {
        let millis = self.duration_millis(presets, max_days)?;
        Ok(now_unix_ms.saturating_add(i64::try_from(millis).unwrap_or(i64::MAX)))
    }
}

pub struct SnoozeDialog<'a, M> {
    page: Element<'a, M>,
    draft: &'a SnoozeDraft,
    presets: &'a [SnoozeOption],
    count: usize,
    max_days: u32,
    on_message: Rc<dyn Fn(SnoozeMessage) -> M + 'a>,
    on_confirm: M,
    on_cancel: M,
}

impl<'a, M: Clone + 'a> SnoozeDialog<'a, M> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        page: impl Into<Element<'a, M>>,
        draft: &'a SnoozeDraft,
        presets: &'a [SnoozeOption],
        count: usize,
        max_days: u32,
        on_message: impl Fn(SnoozeMessage) -> M + 'a,
        on_confirm: M,
        on_cancel: M,
    ) -> Self {
        Self {
            page: page.into(),
            draft,
            presets,
            count,
            max_days,
            on_message: Rc::new(on_message),
            on_confirm,
            on_cancel,
        }
    }

    pub fn title(&self) -> String {
        if self.count == 1 {
            "Snooze 1 alert".to_owned()
        } else {
            format!("Snooze {} alerts", self.count)
        }
    }

    pub fn view(self, p: Palette) -> Element<'a, M> {
        let result = self.draft.duration_millis(self.presets, self.max_days);
        let title = self.title();
        let emit = self.on_message;

        let mut choices = row![].spacing(8);
        for (index, option) in self.presets.iter().enumerate() {
            let emit = Rc::clone(&emit);
            choices = choices.push(form::chip(
                p,
                option.label.clone(),
                self.draft.choice == SnoozeChoice::Preset(index),
                emit(SnoozeMessage::Choose(SnoozeChoice::Preset(index))),
            ));
        }
        choices = choices.push(form::chip(
            p,
            "Custom",
            self.draft.choice == SnoozeChoice::Custom,
            emit(SnoozeMessage::Choose(SnoozeChoice::Custom)),
        ));

        let mut content = column![choices.wrap()].spacing(12);
        if self.draft.choice == SnoozeChoice::Custom {
            let on_amount = Rc::clone(&emit);
            let mut input = text_input("Amount", &self.draft.amount)
                .on_input(move |v| on_amount(SnoozeMessage::Amount(v)))
                .size(13)
                .padding([6, 10])
                .width(120)
                .style(p.text_input());
            if result.is_ok() {
                input = input.on_submit(self.on_confirm.clone());
            }
            let on_unit = Rc::clone(&emit);
            let unit = pick_list(
                SnoozeUnit::ALL,
                Some(self.draft.unit),
                move |u: SnoozeUnit| on_unit(SnoozeMessage::Unit(u)),
            )
            .text_size(13)
            .style(p.pick_list())
            .menu_style(p.menu());
            content = content.push(row![input, unit].spacing(8).align_y(Alignment::Center));
            match &result {
                Err(error) => {
                    content = content.push(text(error.message()).size(12).color(p.danger));
                }
                Ok(_) => {
                    content =
                        content.push(form::muted_text(p, format!("Up to {} days", self.max_days)));
                }
            }
        }

        let footer = row![
            space().width(Length::Fill),
            form::action_button(p, "Cancel", ButtonKind::Ghost, Some(self.on_cancel.clone())),
            form::action_button(
                p,
                "Snooze",
                ButtonKind::Primary,
                result.is_ok().then(|| self.on_confirm.clone())
            ),
        ]
        .spacing(8);

        Modal::new(self.page, modal::body(p, content), self.on_cancel)
            .title(title)
            .footer(footer)
            .size(ModalSize::Narrow)
            .view(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::space as blank;

    use SnoozeUnit::{Days, Hours, Minutes};

    fn presets() -> Vec<SnoozeOption> {
        vec![
            SnoozeOption::new("15 minutes", 900_000),
            SnoozeOption::new("1 hour", 3_600_000),
        ]
    }

    #[test]
    fn parses_whole_amounts() {
        assert_eq!(parse_custom("15", Minutes, 14), Ok(900_000));
        assert_eq!(parse_custom("2", Hours, 14), Ok(7_200_000));
        assert_eq!(parse_custom(" 3 ", Minutes, 14), Ok(180_000));
    }

    #[test]
    fn cap_is_inclusive_and_rejects_beyond() {
        let too_long = Err(SnoozeError::TooLong { max_days: 14 });
        assert!(parse_custom("14", Days, 14).is_ok());
        assert_eq!(parse_custom("15", Days, 14), too_long);
        assert!(parse_custom("20160", Minutes, 14).is_ok());
        assert_eq!(parse_custom("20161", Minutes, 14), too_long);
        assert!(parse_custom("336", Hours, 14).is_ok());
        assert_eq!(parse_custom("337", Hours, 14), too_long);
    }

    #[test]
    fn rejects_malformed_input() {
        assert_eq!(parse_custom("", Minutes, 14), Err(SnoozeError::Empty));
        assert_eq!(parse_custom("  ", Minutes, 14), Err(SnoozeError::Empty));
        assert_eq!(parse_custom("0", Minutes, 14), Err(SnoozeError::Zero));
        for bad in ["1.5", "-3", "+4", "abc", "1 2"] {
            assert_eq!(
                parse_custom(bad, Minutes, 14),
                Err(SnoozeError::NotWhole),
                "{bad}"
            );
        }
    }

    #[test]
    fn absurd_amounts_do_not_overflow() {
        assert!(parse_custom("99999999999999999999", Days, 14).is_err());
        assert!(parse_custom("18446744073709551615", Days, 14).is_err());
        assert!(parse_custom("18446744073709551615", Minutes, 14).is_err());
    }

    #[test]
    fn default_draft_selects_the_first_preset() {
        let draft = SnoozeDraft::default();
        assert_eq!(draft.duration_millis(&presets(), 14), Ok(900_000));
    }

    #[test]
    fn custom_choice_validates_and_presets_ignore_custom_fields() {
        let mut draft = SnoozeDraft::default();
        draft.update(SnoozeMessage::Choose(SnoozeChoice::Custom));
        assert_eq!(
            draft.duration_millis(&presets(), 14),
            Err(SnoozeError::Empty)
        );
        draft.update(SnoozeMessage::Amount("abc".into()));
        assert!(draft.duration_millis(&presets(), 14).is_err());
        draft.update(SnoozeMessage::Choose(SnoozeChoice::Preset(1)));
        assert_eq!(draft.duration_millis(&presets(), 14), Ok(3_600_000));
        draft.update(SnoozeMessage::Amount("2".into()));
        draft.update(SnoozeMessage::Unit(Hours));
        assert_eq!(draft.duration_millis(&presets(), 14), Ok(7_200_000));
    }

    #[test]
    fn until_adds_the_duration_to_now() {
        let draft = SnoozeDraft::default();
        assert_eq!(
            draft.until_unix_ms(&presets(), 14, 1_000),
            Ok(1_000 + 900_000)
        );
        let bad = SnoozeDraft {
            choice: SnoozeChoice::Custom,
            ..SnoozeDraft::default()
        };
        assert!(bad.until_unix_ms(&presets(), 14, 1_000).is_err());
    }

    #[test]
    fn dialog_builds_for_presets_and_for_custom_with_error() {
        let options = presets();
        let p = Palette::default();
        let preset = SnoozeDraft::default();
        let _: Element<'_, SnoozeMessage> = SnoozeDialog::new(
            blank(),
            &preset,
            &options,
            1,
            14,
            |m| m,
            SnoozeMessage::Amount(String::new()),
            SnoozeMessage::Amount(String::new()),
        )
        .view(p);
        let custom = SnoozeDraft {
            choice: SnoozeChoice::Custom,
            amount: "1.5".into(),
            unit: Days,
        };
        let dialog = SnoozeDialog::new(
            blank(),
            &custom,
            &options,
            3,
            14,
            |m| m,
            SnoozeMessage::Amount(String::new()),
            SnoozeMessage::Amount(String::new()),
        );
        assert_eq!(dialog.title(), "Snooze 3 alerts");
        let _: Element<'_, SnoozeMessage> = dialog.view(p);
    }
}
