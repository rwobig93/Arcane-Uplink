//! The evidence behind an incident's likely cause, shared by the incident and hop dialogs: why
//! the hop was picked, the hops around it as measured when the incident fired, and the
//! reasons the pick may be wrong.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length};
use uplink_proto::reachability::{HopEvidence, HopRole, IncidentAnalysis};

use super::super::hop_format::{format_loss, format_ms};
use super::super::Message;
use crate::copy;
use crate::kit::badge::{Badge, Tone};
use crate::kit::form::muted_text;
use crate::theme::Palette;

const TTL_WIDTH: f32 = 36.0;
const ROLE_WIDTH: f32 = 130.0;
const LOSS_WIDTH: f32 = 64.0;

/// Basis, headline numbers, per-hop table and caveats of `analysis`. The row at `highlight_ttl`
/// is set apart; without one the cause row is.
pub fn section<'a>(
    analysis: &IncidentAnalysis,
    highlight_ttl: Option<u8>,
    p: Palette,
) -> Element<'a, Message> {
    let mut facts = column![text(copy::cause_basis_text(analysis.basis))
        .size(13)
        .color(p.text)]
    .spacing(4);
    facts = facts.push(muted_text(
        p,
        format!(
            "Failed checks behind this verdict: {}",
            analysis.failed_runs
        ),
    ));
    if let Some(loss) = analysis.destination_loss_pct {
        facts = facts.push(muted_text(
            p,
            format!("Loss at the target: {}", format_loss(loss)),
        ));
    }
    if let Some(ratio) = analysis.persistence_ratio {
        facts = facts.push(muted_text(
            p,
            format!(
                "Share of the target's loss that continues from the cause: {:.0}%",
                ratio * 100.0
            ),
        ));
    }

    let mut content = column![facts].spacing(10);
    if !analysis.hops.is_empty() {
        content = content.push(table(analysis, highlight_ttl, p));
    }
    if !analysis.caveats.is_empty() {
        let caveats = analysis
            .caveats
            .iter()
            .map(|c| muted_text(p, format!("- {}", copy::analysis_caveat_text(c))));
        content = content.push(column(caveats).spacing(2));
    }
    content.into()
}

fn table<'a>(
    analysis: &IncidentAnalysis,
    highlight_ttl: Option<u8>,
    p: Palette,
) -> Element<'a, Message> {
    let heading = row![
        cell("Hop", p).width(TTL_WIDTH),
        cell("Address", p).width(Length::FillPortion(3)),
        cell("Role", p).width(ROLE_WIDTH),
        cell("Loss", p).width(LOSS_WIDTH),
        cell("Round trip", p).width(Length::FillPortion(2)),
    ]
    .spacing(12)
    .padding([0, 6]);
    let rows = analysis
        .hops
        .iter()
        .map(|hop| evidence_row(hop, highlight_ttl, p));
    column![heading, column(rows).spacing(4)].spacing(6).into()
}

fn cell<'a>(label: &'a str, p: Palette) -> iced::widget::Text<'a> {
    text(label).size(12).color(p.text_secondary)
}

fn evidence_row<'a>(
    hop: &HopEvidence,
    highlight_ttl: Option<u8>,
    p: Palette,
) -> Element<'a, Message> {
    let set_apart = match highlight_ttl {
        Some(ttl) => hop.ttl == ttl,
        None => hop.role == HopRole::Cause,
    };
    let address = match hop.address {
        Some(address) if hop.answered => text(address.to_string()).size(13).color(p.text),
        Some(address) => text(format!("{address} (silent)"))
            .size(13)
            .color(p.text_muted),
        None => text("no reply").size(13).color(p.text_muted),
    };
    let role_tone = if hop.role == HopRole::Cause {
        Tone::Danger
    } else {
        Tone::Neutral
    };
    let mut rtt = format_ms(hop.rtt_avg_ms);
    if let Some(healthy) = hop.rtt_healthy_ms {
        rtt.push_str(&format!(" (healthy {})", format_ms(Some(healthy))));
    }
    let line = row![
        text(hop.ttl.to_string())
            .size(13)
            .color(p.text_muted)
            .width(TTL_WIDTH),
        address.width(Length::FillPortion(3)),
        container(
            Badge::new(copy::hop_role_label(hop.role))
                .tone(role_tone)
                .view(p)
        )
        .width(ROLE_WIDTH),
        text(format_loss(hop.loss_pct))
            .size(13)
            .color(p.text)
            .width(LOSS_WIDTH),
        text(rtt)
            .size(13)
            .color(p.text)
            .width(Length::FillPortion(2)),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let line = container(line).padding([4, 6]).width(Length::Fill);
    if set_apart {
        line.style(p.panel()).into()
    } else {
        line.into()
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::reachability::{AnalysisCaveat, CauseBasis, HopRef};

    use super::*;

    fn analysis() -> IncidentAnalysis {
        IncidentAnalysis {
            basis: CauseBasis::LossOnset,
            cause: HopRef {
                ttl: 2,
                address: None,
                enrichment: None,
            },
            failed_runs: 2,
            streak_started_unix_ms: None,
            destination_loss_pct: Some(40.0),
            persistence_ratio: Some(0.9),
            hops: vec![HopEvidence {
                ttl: 2,
                address: None,
                role: HopRole::Cause,
                answered: false,
                sent: 5,
                received: 0,
                loss_pct: 100.0,
                rtt_avg_ms: None,
                rtt_healthy_ms: Some(12.0),
            }],
            caveats: vec![
                AnalysisCaveat::CauseDidNotReply,
                AnalysisCaveat::NoTraceData,
            ],
        }
    }

    #[test]
    fn the_evidence_section_builds_with_and_without_a_highlight() {
        let _ = section(&analysis(), None, Palette::default());
        let _ = section(&analysis(), Some(1), Palette::default());
        let mut bare = analysis();
        bare.hops.clear();
        bare.caveats.clear();
        let _ = section(&bare, None, Palette::default());
    }
}
