//! Incident dialog: what happened, the likely cause and why, how an outage ended, and the
//! report actions of one incident.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::{HopRef, ReachabilityEvent, ReachabilityEventRecord};

use super::super::hop_format::{asn_label, format_ms};
use super::super::model::incident_detail::{has_analysis, IncidentDetail, IncidentOutcome};
use super::super::model::incident_events::{blamed_hop_of, EventKey, PathChange};
use super::super::model::incident_report::{report_format_label, REPORT_FORMATS};
use super::super::{Loadable, Message, State};
use super::{evidence, incidents::kind_tone, path_history};
use crate::copy;
use crate::features::alerts::rule_preview::spoken_duration;
use crate::format::UNKNOWN;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, error_text, muted_text};
use crate::kit::last_updated::format_absolute;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Section;
use crate::theme::{ButtonKind, Palette};

/// The dialog over `page`; the caller only asks while the dialog is open.
pub fn dialog<'a>(
    state: &'a State,
    detail: &'a IncidentDetail,
    p: Palette,
    page: Element<'a, Message>,
) -> Element<'a, Message> {
    let key = detail.key();
    let name = state.target_name(&key.target_id);
    let body: Element<'a, Message> = match detail.record() {
        Loadable::Idle | Loadable::Loading => EmptyState::new("Loading incident...").view(p),
        Loadable::Unavailable(reason) => super::needs_service(p, "Incident details", reason),
        Loadable::Failed(message) => EmptyState::new("Could not load the incident")
            .description(message.clone())
            .view(p),
        Loadable::Ready(None) => not_stored(&name, p),
        Loadable::Ready(Some(record)) => modal::body(p, details(state, detail, record, &name, p)),
    };
    let footer: Element<'a, Message> = match detail.found_record() {
        Some(record) => footer(state, key, record, p),
        None => row![
            space().width(Length::Fill),
            action_button(p, "Close", ButtonKind::Ghost, Some(Message::CloseIncident)),
        ]
        .into(),
    };
    Modal::new(page, body, Message::CloseIncident)
        .title(format!("Incident - {name}"))
        .footer(footer)
        .size(ModalSize::Wide)
        .anchored(true)
        .view(p)
}

fn not_stored<'a>(name: &str, p: Palette) -> Element<'a, Message> {
    EmptyState::new("This incident is no longer stored")
        .description(format!(
            "It is older than the incident retention of the Arcane Uplink service, so its details are gone. Other incidents of {name} may still be listed."
        ))
        .action(action_button(
            p,
            "Show incidents",
            ButtonKind::Primary,
            Some(Message::ShowIncidentList),
        ))
        .view(p)
}

fn details<'a>(
    state: &'a State,
    detail: &'a IncidentDetail,
    record: &'a ReachabilityEventRecord,
    name: &str,
    p: Palette,
) -> Element<'a, Message> {
    let key = detail.key();
    let outcome = detail.outcome();
    let at = format_absolute(u64::try_from(key.ts_unix_ms).unwrap_or(0));

    let mut header = row![
        Badge::new(copy::reachability_event_label(key.kind))
            .tone(kind_tone(key.kind))
            .view(p),
        text(name.to_owned()).size(15).color(p.text),
        text(at).size(13).color(p.text_muted),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    match outcome {
        IncidentOutcome::Ongoing => {
            header = header.push(Badge::new("Ongoing").tone(Tone::Danger).view(p));
        }
        IncidentOutcome::Resolved { .. } => {
            header = header.push(Badge::new("Resolved").tone(Tone::Success).view(p));
        }
        IncidentOutcome::NotAnOutage => {}
    }

    let mut sections = column![header].spacing(14);
    sections = sections
        .push(Section::new("What happened", what_happened(record, outcome, key, p)).view(p));
    if let ReachabilityEvent::PathChanged { .. } = record.event {
        if let Some(change) = PathChange::from_event(&record.event) {
            sections = sections
                .push(Section::new("Route change", path_history::pair_table(&change, p)).view(p));
        }
    }
    if has_analysis(key.kind) {
        sections = sections.push(Section::new("Likely cause", cause(detail, record, p)).view(p));
    }
    if let Some(error) = state.report_errors.get(key) {
        sections = sections.push(error_text(p, error.clone()));
    }
    sections.into()
}

fn what_happened<'a>(
    record: &ReachabilityEventRecord,
    outcome: IncidentOutcome,
    key: &EventKey,
    p: Palette,
) -> Element<'a, Message> {
    let mut facts: Vec<String> = Vec::new();
    let mut fact = |line: String| facts.push(line);
    match &record.event {
        ReachabilityEvent::EndpointDown {
            consecutive_failures,
            ..
        }
        | ReachabilityEvent::HopFailure {
            consecutive_failures,
            ..
        } => fact(format!("Consecutive failed checks: {consecutive_failures}")),
        ReachabilityEvent::HighLatency {
            rtt_ms,
            threshold_ms,
            ..
        } => fact(format!(
            "Round trip {} against a limit of {}",
            format_ms(Some(*rtt_ms)),
            format_ms(Some(*threshold_ms))
        )),
        ReachabilityEvent::PacketLoss {
            loss_pct,
            threshold_pct,
            ..
        } => fact(format!(
            "Loss {loss_pct:.0}% against a limit of {threshold_pct:.0}%"
        )),
        ReachabilityEvent::EndpointRecovered { down_for_ms, .. } => {
            fact(format!("Was down for {}", spoken_duration(*down_for_ms)));
        }
        ReachabilityEvent::PathChanged { .. }
        | ReachabilityEvent::HopsSilentDestinationReachable { .. } => {}
    }
    match outcome {
        IncidentOutcome::Resolved {
            recovered_at,
            down_for_ms,
        } => fact(format!(
            "Down until {} ({})",
            format_absolute(u64::try_from(recovered_at).unwrap_or(0)),
            spoken_duration(down_for_ms)
        )),
        IncidentOutcome::Ongoing => fact(format!(
            "Down since {} with no recovery recorded",
            format_absolute(u64::try_from(key.ts_unix_ms).unwrap_or(0))
        )),
        IncidentOutcome::NotAnOutage => {}
    }
    column![
        text(record.summary.clone()).size(13).color(p.text),
        column(facts.into_iter().map(|line| muted_text(p, line))).spacing(4),
    ]
    .spacing(4)
    .into()
}

/// Host or address, then network, of a blamed hop.
pub(super) fn hop_ref_label(hop: &HopRef) -> String {
    let host = hop
        .enrichment
        .as_ref()
        .and_then(|e| e.rdns.clone())
        .or_else(|| hop.address.map(|a| a.to_string()))
        .unwrap_or_else(|| "no reply".to_owned());
    let network = asn_label(hop.enrichment.as_ref());
    if network == UNKNOWN {
        format!("Hop {} - {host}", hop.ttl)
    } else {
        format!("Hop {} - {host} - {network}", hop.ttl)
    }
}

fn cause<'a>(
    detail: &'a IncidentDetail,
    record: &ReachabilityEventRecord,
    p: Palette,
) -> Element<'a, Message> {
    match detail.analysis() {
        Loadable::Idle | Loadable::Loading => muted_text(p, "Loading evidence..."),
        Loadable::Unavailable(reason) => muted_text(p, reason.clone()),
        Loadable::Failed(message) => error_text(p, message.clone()),
        Loadable::Ready(None) => {
            let mut lines =
                column![muted_text(p, "No evidence was recorded for this incident")].spacing(4);
            if let Some(hop) = blamed_hop_of(&record.event) {
                lines = lines.push(text(hop_ref_label(hop)).size(13).color(p.text));
            }
            lines.into()
        }
        Loadable::Ready(Some(analysis)) => column![
            text(hop_ref_label(&analysis.cause)).size(14).color(p.text),
            evidence::section(analysis, None, p),
        ]
        .spacing(10)
        .into(),
    }
}

fn footer<'a>(
    state: &'a State,
    key: &EventKey,
    record: &ReachabilityEventRecord,
    p: Palette,
) -> Element<'a, Message> {
    let busy = state.report_busy.as_ref();
    let saves = REPORT_FORMATS.into_iter().map(|format| {
        let label = report_format_label(format);
        let this_busy = busy.is_some_and(|(k, f)| k == key && *f == format);
        let text = if this_busy {
            format!("Saving {label}...")
        } else {
            format!("Save {label}")
        };
        action_button(
            p,
            text,
            ButtonKind::Ghost,
            busy.is_none()
                .then(|| Message::SaveReport(key.clone(), format)),
        )
    });
    let hop = blamed_hop_of(&record.event).filter(|_| state.has_target(&key.target_id));
    let mut actions = row![space().width(Length::Fill)]
        .spacing(8)
        .align_y(Alignment::Center);
    if let Some(hop) = hop {
        actions = actions.push(action_button(
            p,
            "Open hop details",
            ButtonKind::Ghost,
            Some(Message::OpenIncidentHop(
                key.target_id.clone(),
                hop.ttl,
                hop.address,
            )),
        ));
    }
    actions = actions.extend(saves);
    actions
        .push(action_button(
            p,
            "Close",
            ButtonKind::Primary,
            Some(Message::CloseIncident),
        ))
        .into()
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use uplink_proto::reachability::{HopEnrichment, ReachabilityEventKind};

    use super::*;
    use crate::shell::ctx::AppCtx;

    fn state() -> (Runtime, State) {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        (runtime, state)
    }

    fn records() -> Vec<ReachabilityEventRecord> {
        let hop = HopRef {
            ttl: 2,
            address: None,
            enrichment: None,
        };
        [
            ReachabilityEvent::EndpointDown {
                target_id: "t".into(),
                consecutive_failures: 3,
                blamed_hop: Some(hop.clone()),
                ts_unix_ms: 1_000,
            },
            ReachabilityEvent::EndpointRecovered {
                target_id: "t".into(),
                down_for_ms: 5_000,
                ts_unix_ms: 6_000,
            },
            ReachabilityEvent::HighLatency {
                target_id: "t".into(),
                rtt_ms: 300.0,
                threshold_ms: 100.0,
                ts_unix_ms: 7_000,
            },
            ReachabilityEvent::PacketLoss {
                target_id: "t".into(),
                loss_pct: 20.0,
                threshold_pct: 5.0,
                from_hop: Some(hop.clone()),
                ts_unix_ms: 8_000,
            },
            ReachabilityEvent::PathChanged {
                target_id: "t".into(),
                baseline: vec![None],
                observed: vec![None, None],
                baseline_labels: Vec::new(),
                observed_labels: Vec::new(),
                ts_unix_ms: 9_000,
            },
            ReachabilityEvent::HopFailure {
                target_id: "t".into(),
                hop,
                consecutive_failures: 2,
                ts_unix_ms: 10_000,
            },
            ReachabilityEvent::HopsSilentDestinationReachable {
                target_id: "t".into(),
                ts_unix_ms: 11_000,
            },
        ]
        .into_iter()
        .map(|event| ReachabilityEventRecord {
            event,
            summary: "summary".into(),
        })
        .collect()
    }

    #[test]
    fn every_event_kind_renders_a_dialog() {
        let (_rt, mut state) = state();
        for record in records() {
            let key = EventKey::of(&record);
            state.incident_detail = Some(IncidentDetail::found(key, record, records()));
            let detail = state.incident_detail.as_ref().unwrap();
            let _ = dialog(&state, detail, Palette::default(), space().into());
        }
    }

    #[test]
    fn a_missing_incident_and_a_loading_one_render() {
        let (_rt, mut state) = state();
        let key = EventKey {
            kind: ReachabilityEventKind::EndpointDown,
            target_id: "t".into(),
            ts_unix_ms: 1,
        };
        state.incident_detail = Some(IncidentDetail::loading(key.clone()));
        let _ = dialog(
            &state,
            state.incident_detail.as_ref().unwrap(),
            Palette::default(),
            space().into(),
        );
        let mut gone = IncidentDetail::loading(key.clone());
        gone.set_record(&key, Ok(Vec::new()));
        let _ = dialog(&state, &gone, Palette::default(), space().into());
    }

    #[test]
    fn a_blamed_hop_reads_as_host_then_network() {
        let hop = HopRef {
            ttl: 4,
            address: Some("10.0.0.4".parse().unwrap()),
            enrichment: Some(HopEnrichment {
                rdns: Some("edge.example.net".into()),
                asn: Some(64500),
                as_name: Some("Example".into()),
                ..HopEnrichment::default()
            }),
        };
        assert_eq!(
            hop_ref_label(&hop),
            "Hop 4 - edge.example.net - AS64500 (Example)"
        );
        let bare = HopRef {
            ttl: 1,
            address: None,
            enrichment: None,
        };
        assert_eq!(hop_ref_label(&bare), "Hop 1 - no reply");
    }
}
