//! Data tab: retention window and sampling interval.
//!
//! No pillar exposes a retention or sampling command yet, so these are validated inputs that
//! are not persisted; the checks match what the agent will enforce once it does.

use iced::widget::column;
use iced::Element;

use super::form::{error_line, field, hint, panel, text_field};
use super::validation::{parse_number, validate_retention_days, validate_sampling_interval_ms};
use crate::kit::badge::{Badge, Tone};
use crate::shell::ctx::ViewCtx;

#[derive(Debug, Clone)]
pub enum Message {
    Retention(String),
    Sampling(String),
}

#[derive(Debug)]
pub struct State {
    retention: String,
    sampling: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            retention: "30".into(),
            sampling: "1000".into(),
        }
    }
}

impl State {
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Retention(text) => self.retention = text,
            Message::Sampling(text) => self.sampling = text,
        }
    }

    pub fn retention_error(&self) -> Option<String> {
        validate_retention_days(parse_number(&self.retention)).err()
    }

    pub fn sampling_error(&self) -> Option<String> {
        validate_sampling_interval_ms(parse_number(&self.sampling)).err()
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let mut body = column![Badge::new("Preview - not yet persisted to the agent")
            .tone(Tone::Info)
            .view(p)]
        .spacing(12);

        let mut retention = column![field(
            "Retention window (days)",
            text_field("30", &self.retention, Some(Message::Retention), 160, p),
            p,
        )]
        .spacing(4);
        if let Some(error) = self.retention_error() {
            retention = retention.push(error_line(error, p));
        }
        let mut sampling = column![field(
            "Sampling interval (ms)",
            text_field("1000", &self.sampling, Some(Message::Sampling), 160, p),
            p,
        )]
        .spacing(4);
        if let Some(error) = self.sampling_error() {
            sampling = sampling.push(error_line(error, p));
        }
        body = body.push(retention).push(sampling).push(hint(
            "These values will apply once a pillar exposes a retention and sampling command; \
             saving is disabled in the meantime.",
            p,
        ));
        panel("Data retention and sampling", body, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let state = State::default();
        assert_eq!(state.retention_error(), None);
        assert_eq!(state.sampling_error(), None);
    }

    #[test]
    fn invalid_input_reports_the_field_error() {
        let mut state = State::default();
        state.update(Message::Retention("0".into()));
        state.update(Message::Sampling("abc".into()));
        assert!(state
            .retention_error()
            .unwrap()
            .contains("between 1 and 365"));
        assert!(state.sampling_error().unwrap().contains("whole number"));
    }
}
