//! Rendering for the alerts screen.

use iced::widget::{column, container, pick_list, responsive, row, scrollable, space, text};
use iced::{Alignment, Element, Length};
use uplink_proto::alerts::{AlertRecord, AlertState, ChannelView, Rule};

use super::format::{
    format_date_time, is_alert_snoozed, severity_label, severity_tone, SnoozePreset,
    SNOOZE_PRESETS, UNKNOWN_VALUE,
};
use super::options::Lookups;
use super::rule_kinds::RuleKindTag;
use super::rule_preview::describe_rule;
use super::{Availability, Message, State, ALERTS_TAB, CHANNELS_TAB, QUIET_HOURS_TAB, RULES_TAB};
use crate::copy;
use crate::kit::badge::{Badge, Tone};
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, caption, card, cell, small_button};
use crate::kit::modal::{Modal, ModalSize};
use crate::kit::status_glyph::StatusGlyph;
use crate::kit::tabs::Tabs;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};
use uplink_core::time::now_unix_ms;

use super::channel_kinds::ChannelKindTag;

const BADGE_WIDTH: f32 = 90.0;
const STATE_WIDTH: f32 = 100.0;
const DATE_WIDTH: f32 = 170.0;
/// Below this width the alerts table scrolls sideways instead of squeezing its flexible columns.
const ALERT_TABLE_MIN_WIDTH: f32 = 1180.0;
const NO_DATA_LABEL: &str = "No data yet";
const NO_DATA_HELP: &str =
    "This rule's reading has not reported since the service started. Check the reading name.";

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let body = match &state.availability {
        Availability::Unavailable(reason) => EmptyState::new(copy::service_needed("Alerts"))
            .description(reason.clone())
            .view(p),
        Availability::Error(message) => EmptyState::new("Could not load alerts")
            .description(message.clone())
            .view(p),
        Availability::Loading => EmptyState::new("Loading alerts...").view(p),
        Availability::Ready => tab_body(state, p, ctx),
    };
    let page = column![
        text("Alerts").size(22).color(p.text),
        Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock),
        body,
    ]
    .spacing(12)
    .padding(16)
    .width(Length::Fill)
    .height(Length::Fill)
    .into();
    modals(state, p, page)
}

fn modals<'a>(state: &'a State, p: Palette, page: Element<'a, Message>) -> Element<'a, Message> {
    if let Some(editor) = &state.rule_editor {
        let title = if editor.is_new() {
            "Add rule"
        } else {
            "Edit rule"
        };
        return Modal::new(
            page,
            editor.view(p, &state.lookups, &state.channels),
            Message::CloseRuleEditor,
        )
        .title(title)
        .footer(editor.footer(p))
        .dismissible(!editor.is_saving())
        .size(ModalSize::Standard)
        .view(p);
    }
    if let Some(form) = &state.channel_form {
        let title = if form.is_new() {
            "Add channel"
        } else {
            "Edit channel"
        };
        return Modal::new(
            page,
            form.view(p, Message::Channel),
            Message::CloseChannelForm,
        )
        .title(title)
        .footer(form.footer(p))
        .dismissible(!form.is_saving())
        .size(ModalSize::Standard)
        .view(p);
    }
    page
}

fn tab_body<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    match state.tabs.selected() {
        ALERTS_TAB => alerts_tab(state, p, ctx),
        RULES_TAB => rules_tab(state, p),
        CHANNELS_TAB => channels_tab(state, p),
        QUIET_HOURS_TAB => scrollable(container(state.quiet_form.view(p)).padding([0, 12]))
            .style(p.scrollable())
            .height(Length::Fill)
            .into(),
        _ => space().into(),
    }
}

fn scroll_list<'a>(p: Palette, rows: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    scrollable(container(column(rows).spacing(6).width(Length::Fill)).padding([0, 12]))
        .style(p.scrollable())
        .height(Length::Fill)
        .into()
}

fn badge<'a>(p: Palette, label: &str, tone: Tone) -> Element<'a, Message> {
    Badge::new(label).tone(tone).view(p)
}

fn header_row<'a>(p: Palette, columns: Vec<(Length, &'static str)>) -> Element<'a, Message> {
    let cells = columns
        .into_iter()
        .map(|(width, label)| cell(width, caption(p, label, None)));
    container(row(cells).spacing(10).padding([0, 12]))
        .width(Length::Fill)
        .into()
}

fn alerts_tab<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let (records, empty, empty_help) = if state.alert_tabs.selected() == 0 {
        (
            &state.active,
            "No active alerts",
            "Everything is within your rules.",
        )
    } else {
        (
            &state.history,
            "No alert history yet",
            "Alerts that have cleared appear here.",
        )
    };
    let list: Element<'a, Message> = if records.is_empty() {
        EmptyState::new(empty).description(empty_help).view(p)
    } else {
        let now = now_unix_ms();
        let table = move |narrow: bool| {
            let rows = records
                .iter()
                .map(|record| alert_row(state, record, p, now))
                .collect();
            let width = if narrow {
                Length::Fixed(ALERT_TABLE_MIN_WIDTH)
            } else {
                Length::Fill
            };
            column![
                header_row(
                    p,
                    vec![
                        (Length::Fixed(BADGE_WIDTH), "Severity"),
                        (Length::FillPortion(3), "Alert"),
                        (Length::Fixed(STATE_WIDTH), "Status"),
                        (Length::Fixed(DATE_WIDTH), "Started"),
                        (Length::FillPortion(2), "Acknowledged"),
                        (Length::Fixed(DATE_WIDTH), "Snoozed until"),
                        (Length::FillPortion(3), "Actions"),
                    ]
                ),
                scroll_list(p, rows),
            ]
            .spacing(6)
            .width(width)
            .height(Length::Fill)
        };
        responsive(move |size| {
            if size.width < ALERT_TABLE_MIN_WIDTH {
                scrollable(table(true))
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(6).scroller_width(6),
                    ))
                    .style(p.scrollable())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                table(false).into()
            }
        })
        .into()
    };
    column![
        Tabs::new(&state.alert_tab_items, &state.alert_tabs, Message::AlertTab).view(p, ctx.clock),
        list,
    ]
    .spacing(10)
    .height(Length::Fill)
    .into()
}

fn alert_row<'a>(
    state: &'a State,
    record: &'a AlertRecord,
    p: Palette,
    now: i64,
) -> Element<'a, Message> {
    let pending = state.pending_alert == Some(record.id);
    let acknowledged = record.acknowledged_at_unix_ms.is_some();
    let snoozed = is_alert_snoozed(record, now);
    let firing = record.state == AlertState::Firing;
    let state_tone = if firing { Tone::Danger } else { Tone::Success };
    let state_label = if firing { "Active" } else { "Cleared" };

    let acknowledged_text = match record.acknowledged_at_unix_ms {
        Some(at) => format!(
            "{} @ {}",
            record.acknowledged_by.as_deref().unwrap_or("unknown"),
            format_date_time(Some(at))
        ),
        None => UNKNOWN_VALUE.to_owned(),
    };

    let ack = small_button(
        p,
        if acknowledged {
            "Acknowledged"
        } else {
            "Acknowledge"
        },
        ButtonKind::Ghost,
        (!acknowledged && !pending).then_some(Message::Acknowledge(record.id)),
    );
    let snooze_control: Element<'a, Message> = if snoozed {
        small_button(
            p,
            "Cancel snooze",
            ButtonKind::Ghost,
            (!pending).then_some(Message::Unsnooze(record.id)),
        )
    } else {
        let chosen = state.snooze_choice(record.id);
        let id = record.id;
        row![
            pick_list(SNOOZE_PRESETS, Some(chosen), move |preset: SnoozePreset| {
                Message::SnoozeChoice(id, preset)
            })
            .text_size(12)
            .padding([3, 8])
            .style(p.pick_list())
            .menu_style(p.menu()),
            small_button(
                p,
                "Snooze",
                ButtonKind::Ghost,
                (!pending).then_some(Message::Snooze(record.id)),
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
    };

    card(
        p,
        row![
            cell(
                Length::Fixed(BADGE_WIDTH),
                badge(
                    p,
                    severity_label(record.severity),
                    severity_tone(record.severity)
                ),
            ),
            cell(
                Length::FillPortion(3),
                text(&record.context.summary).size(13).color(p.text),
            ),
            cell(
                Length::Fixed(STATE_WIDTH),
                StatusGlyph::new(state_tone).label(state_label).view(p),
            ),
            cell(
                Length::Fixed(DATE_WIDTH),
                text(format_date_time(Some(record.fired_unix_ms)))
                    .size(12)
                    .color(p.text_secondary),
            ),
            cell(
                Length::FillPortion(2),
                text(acknowledged_text).size(12).color(p.text_secondary),
            ),
            cell(
                Length::Fixed(DATE_WIDTH),
                text(format_date_time(record.snoozed_until_unix_ms))
                    .size(12)
                    .color(p.text_secondary),
            ),
            cell(
                Length::FillPortion(3),
                row![ack, snooze_control]
                    .spacing(8)
                    .align_y(Alignment::Center),
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
}

fn toolbar<'a>(p: Palette, label: &'static str, message: Message) -> Element<'a, Message> {
    row![action_button(p, label, ButtonKind::Primary, Some(message))].into()
}

fn rules_tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let list: Element<'a, Message> = if state.rules.is_empty() {
        EmptyState::new("No rules yet")
            .description("Add a rule to be told when something needs attention.")
            .action_button("Add rule", ButtonKind::Primary, Message::AddRule)
            .view(p)
    } else {
        let rows = state
            .rules
            .iter()
            .map(|rule| rule_row(rule, state.rule_has_no_data(rule), &state.lookups, p))
            .collect();
        column![
            header_row(
                p,
                vec![
                    (Length::FillPortion(2), "Name"),
                    (Length::FillPortion(2), "Type"),
                    (Length::Fixed(BADGE_WIDTH), "Severity"),
                    (Length::Fixed(BADGE_WIDTH), "Status"),
                    (Length::FillPortion(4), "Alerts when"),
                    (Length::Fixed(130.0), "Actions"),
                ]
            ),
            scroll_list(p, rows),
        ]
        .spacing(6)
        .height(Length::Fill)
        .into()
    };
    column![toolbar(p, "Add rule", Message::AddRule), list]
        .spacing(10)
        .height(Length::Fill)
        .into()
}

fn enabled_badge<'a>(p: Palette, enabled: bool) -> Element<'a, Message> {
    if enabled {
        badge(p, "On", Tone::Success)
    } else {
        badge(p, "Off", Tone::Neutral)
    }
}

fn rule_row<'a>(
    rule: &'a Rule,
    no_data: bool,
    lookups: &Lookups,
    p: Palette,
) -> Element<'a, Message> {
    card(
        p,
        row![
            cell(
                Length::FillPortion(2),
                text(&rule.name).size(13).color(p.text),
            ),
            cell(
                Length::FillPortion(2),
                text(RuleKindTag::of(&rule.kind).label())
                    .size(13)
                    .color(p.text_secondary),
            ),
            cell(
                Length::Fixed(BADGE_WIDTH),
                badge(
                    p,
                    severity_label(rule.severity),
                    severity_tone(rule.severity)
                ),
            ),
            cell(Length::Fixed(BADGE_WIDTH), enabled_badge(p, rule.enabled)),
            cell(Length::FillPortion(4), {
                let description = text(describe_rule(rule, lookups))
                    .size(12)
                    .color(p.text_secondary);
                let mut fires_when = column![description].spacing(4);
                if no_data {
                    fires_when = fires_when.push(
                        Tooltip::new(badge(p, NO_DATA_LABEL, Tone::Warning), NO_DATA_HELP).view(p),
                    );
                }
                fires_when
            }),
            cell(
                Length::Fixed(130.0),
                row![
                    small_button(
                        p,
                        "Edit",
                        ButtonKind::Ghost,
                        Some(Message::EditRule(rule.id.clone())),
                    ),
                    small_button(
                        p,
                        "Delete",
                        ButtonKind::Danger,
                        Some(Message::DeleteRule(rule.id.clone())),
                    ),
                ]
                .spacing(6),
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
}

fn channels_tab<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let list: Element<'a, Message> = if state.channels.is_empty() {
        EmptyState::new("No channels yet")
            .description("Add a channel to choose where alerts are sent.")
            .action_button("Add channel", ButtonKind::Primary, Message::AddChannel)
            .view(p)
    } else {
        let rows = state
            .channels
            .iter()
            .map(|channel| channel_row(channel, p))
            .collect();
        column![
            header_row(
                p,
                vec![
                    (Length::FillPortion(3), "Name"),
                    (Length::FillPortion(2), "Type"),
                    (Length::Fixed(BADGE_WIDTH), "Status"),
                    (Length::Fixed(BADGE_WIDTH), "Credentials"),
                    (Length::Fixed(130.0), "Actions"),
                ]
            ),
            scroll_list(p, rows),
        ]
        .spacing(6)
        .height(Length::Fill)
        .into()
    };
    column![toolbar(p, "Add channel", Message::AddChannel), list]
        .spacing(10)
        .height(Length::Fill)
        .into()
}

fn channel_row<'a>(channel: &'a ChannelView, p: Palette) -> Element<'a, Message> {
    let tag = ChannelKindTag::of(&channel.config.kind);
    let secret: Element<'a, Message> = if !tag.has_secret() {
        text(UNKNOWN_VALUE).size(12).color(p.text_muted).into()
    } else if channel.secret_set {
        badge(p, "Saved", Tone::Success)
    } else {
        badge(p, "Missing", Tone::Warning)
    };
    card(
        p,
        row![
            cell(
                Length::FillPortion(3),
                text(&channel.config.name).size(13).color(p.text),
            ),
            cell(
                Length::FillPortion(2),
                text(tag.label()).size(13).color(p.text_secondary),
            ),
            cell(
                Length::Fixed(BADGE_WIDTH),
                enabled_badge(p, channel.config.enabled),
            ),
            cell(Length::Fixed(BADGE_WIDTH), secret),
            cell(
                Length::Fixed(130.0),
                row![
                    small_button(
                        p,
                        "Edit",
                        ButtonKind::Ghost,
                        Some(Message::EditChannel(channel.config.id.clone())),
                    ),
                    small_button(
                        p,
                        "Delete",
                        ButtonKind::Danger,
                        Some(Message::DeleteChannel(channel.config.id.clone())),
                    ),
                ]
                .spacing(6),
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
}
