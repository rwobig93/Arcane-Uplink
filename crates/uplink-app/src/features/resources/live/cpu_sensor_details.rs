//! The "Details" block under the CPU sensor explanation: the facts the agent observed while
//! diagnosing PawnIO, with a Copy button so they can be pasted into a support request.

use iced::widget::{column, text};
use iced::{Element, Task};
use uplink_proto::resources::{CpuSensorFacts, CpuSensorStatus};

use crate::kit::collapsible::{Collapsible, UiStateToggle};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::field_list::FieldList;
use crate::shell::ctx::AppCtx;
use crate::theme::Palette;

const KEY: &str = "resources.cpu_sensor.details";

#[derive(Debug, Clone)]
pub enum DetailsMessage {
    Toggle(UiStateToggle),
    Block(command_block::Message),
}

/// Rows of "label, value" for the facts a status carries; facts the agent did not observe are
/// left out.
pub fn rows(status: &CpuSensorStatus) -> Vec<(String, String)> {
    let CpuSensorFacts {
        driver_version,
        service_state,
        service_exit_code,
        service_specific_exit_code,
        device_instance_id,
        device_present,
        device_problem_code,
        last_error_code,
        last_error_step,
        memory_integrity,
    } = &status.facts;
    let mut rows = Vec::new();
    let mut add = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            rows.push((label.to_owned(), value));
        }
    };
    add("Status", status.cause.clone());
    add("Driver version", driver_version.clone());
    add(
        "Driver service",
        service_state.as_ref().map(|state| {
            let mut value = state.clone();
            if let Some(code) = service_exit_code {
                value.push_str(&format!(", exit code {code}"));
            }
            if let Some(code) = service_specific_exit_code.filter(|code| *code != 0) {
                value.push_str(&format!(", specific code {code}"));
            }
            value
        }),
    );
    add(
        "Device",
        device_present.map(|present| {
            let id = device_instance_id.as_deref().unwrap_or("none");
            let state = if present { "present" } else { "not present" };
            match device_problem_code {
                Some(code) => format!("{id}, {state}, problem code {code}"),
                None => format!("{id}, {state}"),
            }
        }),
    );
    add(
        "Last Windows error",
        last_error_code.map(|code| match last_error_step {
            Some(step) => format!("{code} at {step}"),
            None => code.to_string(),
        }),
    );
    add(
        "Memory integrity",
        memory_integrity.map(|on| if on { "on" } else { "off" }.to_owned()),
    );
    rows
}

/// The facts as `label: value` lines, the text the Copy button puts on the clipboard.
pub fn text_of(status: &CpuSensorStatus) -> String {
    rows(status)
        .into_iter()
        .map(|(label, value)| format!("{label}: {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// State of the Details block.
#[derive(Debug)]
pub struct CpuSensorDetails {
    open: bool,
    block: CommandBlock,
}

impl Default for CpuSensorDetails {
    fn default() -> Self {
        Self {
            open: false,
            block: CommandBlock::new(String::new()),
        }
    }
}

impl CpuSensorDetails {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Follows the latest status; the copy block is only rebuilt when the facts changed.
    pub fn sync(&mut self, status: Option<&CpuSensorStatus>) {
        let text = status.map(text_of).unwrap_or_default();
        if self.block.command() != text {
            self.block = CommandBlock::new(text);
        }
    }

    pub fn update(&mut self, message: DetailsMessage, ctx: &mut AppCtx) -> Task<DetailsMessage> {
        match message {
            DetailsMessage::Toggle(toggle) => self.open = toggle.open,
            DetailsMessage::Block(message) => {
                if let Some(copied) = self.block.update(message) {
                    ctx.toast(copied.toast());
                    return copied.write();
                }
            }
        }
        Task::none()
    }

    /// `None` when the status has no facts to show.
    pub fn view<'a, M: Clone + 'a>(
        &'a self,
        status: &CpuSensorStatus,
        wrap: fn(DetailsMessage) -> M,
        p: Palette,
    ) -> Option<Element<'a, M>> {
        let rows = rows(status);
        if rows.is_empty() {
            return None;
        }
        let body = column![
            FieldList::new(rows).view::<M>(p),
            self.block
                .view(p)
                .map(move |message| wrap(DetailsMessage::Block(message))),
        ]
        .spacing(8);
        let header = text("Details").size(13).color(p.text_secondary);
        Some(
            Collapsible::new(KEY, self.open, header, body)
                .view(p, move |toggle| wrap(DetailsMessage::Toggle(toggle))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> CpuSensorStatus {
        CpuSensorStatus {
            cause: Some("device_error=open:2".into()),
            facts: CpuSensorFacts {
                driver_version: Some("2.2.0".into()),
                service_state: Some("running".into()),
                service_exit_code: Some(0),
                service_specific_exit_code: Some(0),
                device_instance_id: Some(r"ROOT\PAWNIO\0000".into()),
                device_present: Some(true),
                device_problem_code: Some(22),
                last_error_code: Some(2),
                last_error_step: Some("open".into()),
                memory_integrity: Some(true),
            },
            ..CpuSensorStatus::default()
        }
    }

    #[test]
    fn every_observed_fact_gets_a_row() {
        let rows = rows(&status());
        let value = |label: &str| {
            rows.iter()
                .find(|(l, _)| l == label)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(value("Status"), Some("device_error=open:2"));
        assert_eq!(value("Driver version"), Some("2.2.0"));
        assert_eq!(value("Driver service"), Some("running, exit code 0"));
        assert_eq!(
            value("Device"),
            Some(r"ROOT\PAWNIO\0000, present, problem code 22")
        );
        assert_eq!(value("Last Windows error"), Some("2 at open"));
        assert_eq!(value("Memory integrity"), Some("on"));
    }

    #[test]
    fn unobserved_facts_are_left_out() {
        assert!(rows(&CpuSensorStatus::default()).is_empty());
        let mut status = CpuSensorStatus::default();
        status.facts.driver_version = Some("2.1.0".into());
        assert_eq!(
            rows(&status),
            vec![("Driver version".to_string(), "2.1.0".to_string())]
        );
    }

    #[test]
    fn the_copy_text_is_one_line_per_row_and_follows_the_status() {
        let status = status();
        assert_eq!(text_of(&status).lines().count(), rows(&status).len());
        let mut details = CpuSensorDetails::default();
        details.sync(Some(&status));
        assert_eq!(details.block.command(), text_of(&status));
        details.sync(None);
        assert_eq!(details.block.command(), "");
    }

    #[test]
    fn the_block_builds_only_when_there_are_facts() {
        let details = CpuSensorDetails::default();
        let none: Option<Element<'_, DetailsMessage>> =
            details.view(&CpuSensorStatus::default(), |m| m, Palette::default());
        assert!(none.is_none());
        let some: Option<Element<'_, DetailsMessage>> =
            details.view(&status(), |m| m, Palette::default());
        assert!(some.is_some());
    }
}
