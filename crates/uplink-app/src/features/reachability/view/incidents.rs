//! Incidents tab: the incidents of the loaded range with how each outage ended, filters by target
//! and kind, and per-incident HTML/PDF reports rendered by the agent.

use iced::widget::{column, pick_list, row, space, text, Row};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::ReachabilityEventKind;

use super::super::model::incident_detail::IncidentOutcome;
use super::super::model::incident_events::FEED_LIMIT;
use super::super::model::incident_list::{visible_incidents, IncidentRow, IncidentScope};
use super::super::model::incident_report::{report_format_label, REPORT_FORMATS};
use super::super::{Loadable, Message, State, TargetChoice};
use crate::features::alerts::rule_preview::spoken_duration;
use crate::kit::badge::{Badge, Tone};
use crate::kit::context_area::ContextTrigger;
use crate::kit::context_row::ContextRow;
use crate::kit::empty_state::EmptyState;
use crate::kit::export::ExportButtons;
use crate::kit::form::{chip, error_text, muted_text, small_button};
use crate::kit::last_updated::format_absolute;
use crate::kit::list::ListRow;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::scroll::ScrollPage;
use crate::theme::{ButtonKind, Palette};

pub fn tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let records = state.incidents.records();
    let rows = visible_incidents(records, &state.incident_filter);
    let header = row![
        target_filter(state, p),
        scope_chips(state, p),
        space().width(Length::Fill),
        RangePicker::new(
            TimeRangePreset::UP_TO_30_DAYS,
            Some(state.incidents_range),
            p,
            Message::IncidentsRange
        )
        .view(),
        text("Export").size(12).color(p.text_muted),
        ExportButtons::new(p, Message::ExportIncidents)
            .enabled(!rows.is_empty())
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
        _ if rows.is_empty() => EmptyState::new("No incidents match the filters")
            .description("Change the scope or kind filters to see more of the loaded records.")
            .view(p),
        _ => ScrollPage::new(column(rows.iter().map(|row| incident_row(state, row, p))).spacing(6))
            .view(p),
    };
    let mut page = column![header, kind_chips(state, p)].spacing(8);
    if records.len() >= FEED_LIMIT {
        page = page.push(muted_text(
            p,
            format!(
                "Showing the newest {FEED_LIMIT} events; narrow the range or pick a target to see older ones"
            ),
        ));
    }
    page.push(body).spacing(12).into()
}

/// The target the list is narrowed to, or every target.
fn target_filter<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let all = TargetChoice {
        id: String::new(),
        name: "All targets".into(),
    };
    let options: Vec<TargetChoice> = std::iter::once(all.clone())
        .chain(state.target_choices.iter().cloned())
        .collect();
    let selected = state
        .incident_target
        .as_ref()
        .and_then(|id| options.iter().find(|c| &c.id == id).cloned())
        .or(Some(all));
    let picker = pick_list(options, selected, |choice: TargetChoice| {
        Message::IncidentTarget((!choice.id.is_empty()).then_some(choice.id))
    })
    .text_size(13)
    .padding([6, 10])
    .style(p.pick_list())
    .menu_style(p.menu())
    .width(Length::Fixed(220.0));
    row![text("Target").size(13).color(p.text_secondary), picker]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
}

fn scope_chips<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    row(IncidentScope::ALL.into_iter().map(|scope| {
        chip(
            p,
            scope.label(),
            state.incident_filter.scope == scope,
            Message::IncidentScopeChanged(scope),
        )
    }))
    .spacing(6)
    .align_y(Alignment::Center)
    .into()
}

fn kind_chips<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let chips = state.incident_filter.scope.kinds().into_iter().map(|kind| {
        chip(
            p,
            crate::copy::reachability_event_label(kind),
            state.incident_filter.kinds.contains(&kind),
            Message::ToggleIncidentKind(kind),
        )
    });
    Row::with_children(chips)
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap()
        .into()
}

pub(super) fn kind_tone(kind: ReachabilityEventKind) -> Tone {
    match kind {
        ReachabilityEventKind::EndpointDown | ReachabilityEventKind::HopFailure => Tone::Danger,
        ReachabilityEventKind::EndpointRecovered => Tone::Success,
        ReachabilityEventKind::HighLatency | ReachabilityEventKind::PacketLoss => Tone::Warning,
        ReachabilityEventKind::PathChanged
        | ReachabilityEventKind::HopsSilentDestinationReachable => Tone::Info,
    }
}

fn outcome_badge<'a>(outcome: IncidentOutcome, p: Palette) -> Option<Element<'a, Message>> {
    match outcome {
        IncidentOutcome::Ongoing => Some(Badge::new("Open").tone(Tone::Danger).view(p)),
        IncidentOutcome::Resolved { down_for_ms, .. } => Some(
            Badge::new(format!("Resolved after {}", spoken_duration(down_for_ms)))
                .tone(Tone::Success)
                .view(p),
        ),
        IncidentOutcome::NotAnOutage => None,
    }
}

fn incident_row<'a>(
    state: &'a State,
    incident: &IncidentRow<'a>,
    p: Palette,
) -> Element<'a, Message> {
    let key = incident.key.clone();
    let record = incident.record;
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

    let mut line = row![Badge::new(crate::copy::reachability_event_label(kind))
        .tone(kind_tone(kind))
        .view(p),]
    .spacing(12)
    .align_y(Alignment::Center);
    if let Some(badge) = outcome_badge(incident.outcome, p) {
        line = line.push(badge);
    }
    line = line
        .push(text(at).size(12).color(p.text_muted))
        .push(
            text(record.summary.as_str())
                .size(13)
                .color(p.text)
                .width(Length::Fill),
        )
        .push(row(actions).spacing(6));
    if let Some(path) = state.saved_reports.get(&key) {
        line = line.push(small_button(
            p,
            "Show in folder",
            ButtonKind::Ghost,
            Some(Message::RevealReport(path.clone())),
        ));
    }

    let mut content = column![line].spacing(4);
    if let Some(error) = state.report_errors.get(&key) {
        let mut failure = row![error_text(p, error.clone())]
            .spacing(8)
            .align_y(Alignment::Center);
        if let Some(format) = state.report_retry.get(&key).filter(|_| busy.is_none()) {
            failure = failure.push(small_button(
                p,
                "Retry",
                ButtonKind::Ghost,
                Some(Message::SaveReport(key.clone(), *format)),
            ));
        }
        content = content.push(failure);
    }
    let menu_key = key.clone();
    let keyboard_key = key.clone();
    ContextRow::wrap(
        ListRow::new(content)
            .on_press(Message::OpenIncident(key))
            .on_context(move |bounds| {
                Message::IncidentMenu(keyboard_key.clone(), ContextTrigger::Key(bounds))
            })
            .view(p),
        false,
        move |trigger| Message::IncidentMenu(menu_key.clone(), trigger),
    )
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use uplink_proto::reachability::{ReachabilityEvent, ReachabilityEventRecord};

    use super::super::super::model::incident_list::IncidentFilter;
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
        let records = [record];
        let rows = visible_incidents(&records, &IncidentFilter::default());
        let _ = incident_row(&state, &rows[0], Palette::default());
        let _ = tab(&state, Palette::default());
    }
}
