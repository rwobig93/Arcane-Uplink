//! Hop dialog: the hop's live numbers, why it is or is not the likely cause, the evidence of
//! the current incident and the past incidents that blamed it.

use iced::widget::{column, row, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::{HopBlameRecord, HopStat};

use super::super::hop_format::{asn_label, format_loss, format_ms, host_label, location_label};
use super::super::model::hop_detail::{Finding, HopDetail};
use super::super::model::incident_events::EventKey;
use super::super::{Loadable, Message, State};
use super::evidence;
use crate::copy;
use crate::format::UNKNOWN;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, error_text, muted_text, small_button};
use crate::kit::last_updated::format_absolute;
use crate::kit::list::ListRow;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::pager;
use crate::kit::panel::Section;
use crate::theme::{ButtonKind, Palette};

/// The dialog over `page`; the caller only asks while the dialog is open.
pub fn dialog<'a>(
    state: &'a State,
    detail: &'a HopDetail,
    p: Palette,
    page: Element<'a, Message>,
) -> Element<'a, Message> {
    let key = detail.key();
    let name = state.target_name(&key.target_id);
    let body = column![
        header(detail, p),
        Section::new("Status now", status(detail.stats(), p)).view(p),
        Section::new("Why this hop", reasons(detail, p)).view(p),
        Section::new("Evidence", evidence_view(detail, p)).view(p),
        Section::new(
            "Past incidents blamed on this hop",
            history(state, detail, p)
        )
        .view(p),
    ]
    .spacing(14);
    let has_history = detail.history().ready().is_some_and(|h| !h.is_empty());
    let footer = row![
        Element::from(
            pager::view(detail.pager(), p)
                .on_page(Message::HopHistoryPage)
                .bare()
                .always_show(has_history),
        ),
        space().width(Length::Fill),
        action_button(p, "Close", ButtonKind::Primary, Some(Message::CloseHop)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    Modal::new(page, modal::body(p, body), Message::CloseHop)
        .title(format!("Hop {} - {name}", key.ttl))
        .footer(footer)
        .size(ModalSize::Wide)
        .anchored(true)
        .view(p)
}

fn header<'a>(detail: &HopDetail, p: Palette) -> Element<'a, Message> {
    let key = detail.key();
    let (host, network) = match detail.stats() {
        Some(stats) => {
            let mut network = vec![asn_label(stats.enrichment.as_ref())];
            network.retain(|n| n != UNKNOWN);
            network.extend(location_label(stats.enrichment.as_ref()));
            (host_label(stats), network.join(" - "))
        }
        None => (
            key.address
                .map_or_else(|| UNKNOWN.to_owned(), |a| a.to_string()),
            String::new(),
        ),
    };
    let mut line = row![text(host).size(15).color(p.text)]
        .spacing(12)
        .align_y(Alignment::Center);
    if !network.is_empty() {
        line = line.push(muted_text(p, network));
    }
    if detail.findings().contains(&Finding::IsCause) {
        line = line.push(Badge::new("Likely cause").tone(Tone::Danger).view(p));
    }
    line.into()
}

fn status<'a>(stats: Option<&HopStat>, p: Palette) -> Element<'a, Message> {
    let Some(hop) = stats else {
        return muted_text(
            p,
            "This hop is not on the route being measured right now, so there are no live numbers.",
        );
    };
    let rows = [
        ("Loss", format_loss(hop.loss_pct)),
        (
            "Replies",
            format!("{} of {} probes", hop.received, hop.sent),
        ),
        ("Last", format_ms(hop.last_rtt_ms)),
        ("Average", format_ms(hop.rtt_avg_ms)),
        ("Best", format_ms(hop.rtt_min_ms)),
        ("Worst", format_ms(hop.rtt_max_ms)),
        ("Jitter", format_ms(hop.jitter_ms)),
    ];
    column(rows.into_iter().map(|(label, value)| {
        row![
            text(label).size(13).color(p.text_secondary).width(90),
            text(value).size(13).color(p.text),
        ]
        .spacing(12)
        .into()
    }))
    .spacing(4)
    .into()
}

fn reasons<'a>(detail: &HopDetail, p: Palette) -> Element<'a, Message> {
    column(detail.findings().iter().map(|finding| {
        text(copy::hop_finding_text(finding))
            .size(13)
            .color(p.text)
            .into()
    }))
    .spacing(6)
    .into()
}

fn evidence_view<'a>(detail: &'a HopDetail, p: Palette) -> Element<'a, Message> {
    if detail.incident().is_none() {
        return muted_text(
            p,
            "The target has no incident right now, so there is no evidence to compare against.",
        );
    }
    match detail.analysis() {
        Loadable::Idle => muted_text(p, "The current incident records no hop evidence."),
        Loadable::Loading => muted_text(p, "Loading evidence..."),
        Loadable::Unavailable(reason) => muted_text(p, reason.clone()),
        Loadable::Failed(message) => error_text(p, message.clone()),
        Loadable::Ready(None) => muted_text(p, "No evidence was recorded for this incident"),
        Loadable::Ready(Some(analysis)) => evidence::section(analysis, Some(detail.key().ttl), p),
    }
}

fn history<'a>(state: &'a State, detail: &'a HopDetail, p: Palette) -> Element<'a, Message> {
    match detail.history() {
        Loadable::Idle | Loadable::Loading => muted_text(p, "Loading history..."),
        Loadable::Unavailable(reason) => super::needs_service(p, "Hop history", reason),
        Loadable::Failed(message) => EmptyState::new("Could not load the history")
            .description(message.clone())
            .view(p),
        Loadable::Ready(records) if records.is_empty() => {
            muted_text(p, "No recorded incident has blamed this hop")
        }
        Loadable::Ready(_) => column(
            detail
                .page()
                .iter()
                .map(|record| history_row(state, record, p)),
        )
        .spacing(6)
        .into(),
    }
}

fn history_row<'a>(
    state: &'a State,
    record: &'a HopBlameRecord,
    p: Palette,
) -> Element<'a, Message> {
    let link = EventKey {
        kind: record.kind,
        target_id: record.target_id.clone(),
        ts_unix_ms: record.ts_unix_ms,
    };
    let at = format_absolute(u64::try_from(record.ts_unix_ms).unwrap_or(0));
    let name = if state.has_target(&record.target_id) {
        state.target_name(&record.target_id)
    } else {
        record.target_name.clone()
    };
    ListRow::new(
        row![
            column![
                text(at).size(12).color(p.text_muted),
                text(name).size(12).color(p.text_secondary),
            ]
            .spacing(2)
            .width(150),
            Badge::new(copy::reachability_event_label(record.kind))
                .tone(super::incidents::kind_tone(record.kind))
                .view(p),
            text(record.summary.as_str())
                .size(13)
                .color(p.text)
                .width(Length::Fill),
            small_button(
                p,
                "Open incident",
                ButtonKind::Ghost,
                Some(Message::OpenIncident(link))
            ),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .view(p)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::runtime::Runtime;
    use uplink_proto::reachability::{CauseBasis, ReachabilityEventKind};

    use super::*;
    use crate::features::reachability::model::hop_detail::HopKey;
    use crate::shell::ctx::AppCtx;

    fn hop(ttl: u8) -> HopStat {
        HopStat {
            ttl,
            address: Some(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, ttl))),
            sent: 10,
            received: 9,
            loss_pct: 10.0,
            rtt_min_ms: Some(1.0),
            rtt_avg_ms: Some(2.0),
            rtt_max_ms: Some(3.0),
            jitter_ms: Some(0.5),
            last_rtt_ms: Some(2.0),
            enrichment: None,
        }
    }

    #[test]
    fn the_dialog_builds_loading_loaded_and_without_live_data() {
        let runtime = Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        let key = HopKey {
            target_id: "t".into(),
            ttl: 1,
            address: hop(1).address,
        };
        let mut detail = HopDetail::new(key.clone(), vec![hop(1), hop(2)], None);
        let _ = dialog(&state, &detail, Palette::default(), space().into());
        detail.set_history(
            &key,
            Ok(vec![HopBlameRecord {
                target_id: "t".into(),
                target_name: "Gateway".into(),
                kind: ReachabilityEventKind::HopFailure,
                ts_unix_ms: 5,
                ttl: 1,
                address: None,
                basis: CauseBasis::NoHopAnswered,
                summary: "a hop failed".into(),
            }]),
        );
        let _ = dialog(&state, &detail, Palette::default(), space().into());
        let gone = HopDetail::new(HopKey { ttl: 9, ..key }, Vec::new(), None);
        let _ = dialog(&state, &gone, Palette::default(), space().into());
    }
}
