//! Incidents tab: every target's incidents with the agent-built summary, and per-incident
//! HTML/PDF reports rendered by the agent.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::{ReachabilityEventKind, ReachabilityEventRecord};

use super::super::model::incident_events::EventKey;
use super::super::model::incident_report::{report_format_label, REPORT_FORMATS};
use super::super::{Loadable, Message, State};
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::export::ExportButtons;
use crate::kit::form::{error_text, small_button};
use crate::kit::last_updated::format_absolute;
use crate::kit::list::ListRow;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::scroll::ScrollPage;
use crate::theme::{ButtonKind, Palette};

pub fn tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let records = state.incidents.records();
    let header = row![
        RangePicker::new(
            TimeRangePreset::UP_TO_30_DAYS,
            Some(state.incidents_range),
            p,
            Message::IncidentsRange
        )
        .view(),
        space().width(Length::Fill),
        text("Export").size(12).color(p.text_muted),
        ExportButtons::new(p, Message::ExportIncidents)
            .enabled(!records.is_empty())
            .view(),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let body: Element<'a, Message> = match &state.incidents_status {
        Loadable::Unavailable(reason) => super::needs_service(p, "Incidents", reason),
        Loadable::Failed(message) => EmptyState::new("Could not load incidents")
            .description(message.clone())
            .view(p),
        Loadable::Loading if records.is_empty() => EmptyState::new("Loading incidents...").view(p),
        _ if records.is_empty() => EmptyState::new("No incidents recorded").view(p),
        _ => ScrollPage::new(
            column(records.iter().map(|record| incident_row(state, record, p))).spacing(6),
        )
        .view(p),
    };
    column![header, body].spacing(12).into()
}

fn kind_tone(kind: ReachabilityEventKind) -> Tone {
    match kind {
        ReachabilityEventKind::EndpointDown | ReachabilityEventKind::HopFailure => Tone::Danger,
        ReachabilityEventKind::EndpointRecovered => Tone::Success,
        ReachabilityEventKind::HighLatency | ReachabilityEventKind::PacketLoss => Tone::Warning,
        ReachabilityEventKind::PathChanged
        | ReachabilityEventKind::HopsSilentDestinationReachable => Tone::Info,
    }
}

fn incident_row<'a>(
    state: &'a State,
    record: &'a ReachabilityEventRecord,
    p: Palette,
) -> Element<'a, Message> {
    let key = EventKey::of(record);
    let kind = record.event.kind();
    let at = format_absolute(u64::try_from(record.event.ts_unix_ms()).unwrap_or(0));

    let busy = state.report_busy.as_ref();
    let actions = REPORT_FORMATS.into_iter().map(|format| {
        let label = report_format_label(format);
        let this_busy = busy.is_some_and(|(k, f)| *k == key && *f == format);
        let text = if this_busy {
            format!("Saving {label}...")
        } else {
            format!("Save {label}")
        };
        small_button(
            p,
            text,
            ButtonKind::Ghost,
            busy.is_none()
                .then(|| Message::SaveReport(key.clone(), format)),
        )
    });

    let mut content = column![row![
        Badge::new(crate::copy::reachability_event_label(kind))
            .tone(kind_tone(kind))
            .view(p),
        text(at).size(12).color(p.text_muted),
        text(record.summary.as_str())
            .size(13)
            .color(p.text)
            .width(Length::Fill),
        row(actions).spacing(6),
    ]
    .spacing(12)
    .align_y(Alignment::Center)]
    .spacing(4);
    if let Some(error) = state.report_errors.get(&key) {
        content = content.push(error_text(p, error.clone()));
    }
    ListRow::new(content).view(p)
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use uplink_proto::reachability::ReachabilityEvent;

    use super::*;
    use crate::shell::ctx::AppCtx;

    #[test]
    fn an_incident_row_builds_for_a_sample_record() {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        let record = ReachabilityEventRecord {
            event: ReachabilityEvent::EndpointDown {
                target_id: "web".into(),
                consecutive_failures: 3,
                blamed_hop: None,
                ts_unix_ms: 1_000,
            },
            summary: "web is down".into(),
        };
        let _ = incident_row(&state, &record, Palette::default());
    }
}
