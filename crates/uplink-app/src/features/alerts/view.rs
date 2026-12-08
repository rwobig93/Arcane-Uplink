//! Rendering for the alerts screen.

use iced::widget::{column, container, responsive, row, scrollable, space, text, toggler};
use iced::{Alignment, Element, Length, Padding};
use uplink_proto::alerts::{AlertRecord, ChannelView, Rule};

use super::client::BulkTarget;
use super::detail;
use super::format::{
    acknowledger, format_date_time, severity_label, severity_tone, AlertStatus, UNKNOWN_VALUE,
};
use super::options::Lookups;
use super::rule_kinds::RuleKindTag;
use super::rule_preview::describe_rule;
use super::selection::Banner;
use super::{
    AlertList, Availability, Message, State, ACTIVE_TAB, CHANNELS_TAB, HISTORY_TAB,
    QUIET_HOURS_TAB, RULES_TAB, SNOOZE_MAX_DAYS,
};
use crate::copy;
use crate::kit::badge::{Badge, Tone};
use crate::kit::checkbox;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::{action_button, caption, cell, small_button};
use crate::kit::list::ListRow;
use crate::kit::modal::{Modal, ModalSize};
use crate::kit::pager::{self, group_thousands};
use crate::kit::scroll::{gutter_padding, ScrollPage};
use crate::kit::search_field::SearchField;
use crate::kit::snooze_dialog::SnoozeDialog;
use crate::kit::spinner::{Spinner, SpinnerSize};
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
const ALERT_TABLE_MIN_WIDTH: f32 = 1040.0;
/// History has no selection column, so its table scrolls sideways at a smaller width.
const HISTORY_TABLE_MIN_WIDTH: f32 = 1000.0;
const SELECT_WIDTH: f32 = 32.0;
/// Horizontal inset of a row's surface; two of them line the cells up under the header's 12.
const ROW_INSET: f32 = 6.0;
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
    modals(state, p, page, ctx.window_size)
}

fn modals<'a>(
    state: &'a State,
    p: Palette,
    page: Element<'a, Message>,
    window_size: Option<iced::Size>,
) -> Element<'a, Message> {
    let page = match state.detail_model(now_unix_ms()) {
        Some(model) => detail::view(page, &model, state.busy(), p),
        None => page,
    };
    if let Some(draft) = &state.snooze_dialog {
        return SnoozeDialog::new(
            page,
            draft,
            &state.snooze_presets,
            state.snooze_count(),
            SNOOZE_MAX_DAYS,
            Message::SnoozeDraft,
            Message::ConfirmSnooze,
            Message::CancelSnooze,
        )
        .view(p);
    }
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
        .window_size(window_size)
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
        .window_size(window_size)
        .view(p);
    }
    page
}

fn tab_body<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    match state.tabs.selected() {
        ACTIVE_TAB | HISTORY_TAB => alerts_list(state, p, ctx),
        RULES_TAB => rules_tab(state, p),
        CHANNELS_TAB => channels_tab(state, p),
        QUIET_HOURS_TAB => ScrollPage::new(state.quiet_form.view(p)).view(p),
        _ => space().into(),
    }
}

fn scroll_list<'a>(p: Palette, rows: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    ScrollPage::new(column(rows).spacing(6).width(Length::Fill)).view(p)
}

fn badge<'a>(p: Palette, label: &str, tone: Tone) -> Element<'a, Message> {
    Badge::new(label).tone(tone).view(p)
}

fn header_row<'a>(p: Palette, columns: Vec<(Length, &'static str)>) -> Element<'a, Message> {
    let cells = columns
        .into_iter()
        .map(|(width, label)| cell(width, caption(p, label, None)));
    container(row(cells).spacing(10).padding(gutter_padding()))
        .width(Length::Fill)
        .into()
}

impl AlertList {
    fn min_width(self) -> f32 {
        match self {
            Self::Active => ALERT_TABLE_MIN_WIDTH,
            Self::History => HISTORY_TABLE_MIN_WIDTH,
        }
    }

    /// Whether rows carry a leading checkbox; History is read-only.
    fn has_selection(self) -> bool {
        self == Self::Active
    }

    fn columns(self) -> Vec<(Length, &'static str)> {
        vec![
            (Length::Fixed(BADGE_WIDTH), "Severity"),
            (Length::FillPortion(3), "Alert"),
            (Length::Fixed(STATE_WIDTH), "Status"),
            (Length::Fixed(DATE_WIDTH), "Started"),
            (Length::FillPortion(2), "Acknowledged"),
            (Length::Fixed(DATE_WIDTH), "Snoozed until"),
        ]
    }

    fn empty_title(self) -> &'static str {
        match self {
            Self::Active => "No active alerts",
            Self::History => "No alerts in the last 90 days",
        }
    }

    fn empty_help(self) -> Option<&'static str> {
        match self {
            Self::Active => Some("Everything is within your rules."),
            Self::History => None,
        }
    }
}

/// The pager under a list; absent while the filtered result is empty.
fn list_footer<'a>(state: &State, p: Palette, mode: AlertList) -> Option<Element<'a, Message>> {
    let pager = state.list(mode).pager;
    if pager.total() == 0 {
        return None;
    }
    let on_page: fn(usize) -> Message = match mode {
        AlertList::Active => |page| Message::Page(AlertList::Active, page),
        AlertList::History => |page| Message::Page(AlertList::History, page),
    };
    Some(
        pager::view(&pager, p)
            .on_page(on_page)
            .always_show(true)
            .into(),
    )
}

/// The row under the table header that widens or clears the selection.
fn selection_banner<'a>(p: Palette, banner: Banner) -> Element<'a, Message> {
    let message = match banner {
        Banner::PageSelected { .. } => Message::SelectAllMatching,
        Banner::AllMatching { .. } => Message::ClearSelection,
    };
    container(
        row![
            text(banner.text()).size(12).color(p.text_secondary),
            small_button(p, banner.action_label(), ButtonKind::Ghost, Some(message)),
        ]
        .spacing(8)
        .padding(gutter_padding())
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .into()
}

fn alerts_list<'a>(state: &'a State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let mode = state.alert_list().unwrap_or(AlertList::Active);
    let list_state = state.list(mode);
    let records = &list_state.records;
    let list: Element<'a, Message> = if list_state.unfiltered == 0 {
        let empty = EmptyState::new(mode.empty_title());
        match mode.empty_help() {
            Some(help) => empty.description(help),
            None => empty,
        }
        .view(p)
    } else if list_state.pager.total() == 0 {
        let hint = if mode.has_selection() && state.unacknowledged_only {
            "Turn off Unacknowledged only or change the filter."
        } else {
            "Try different words, or clear the filter."
        };
        EmptyState::new("No alerts match")
            .description(hint)
            .action_button(
                "Clear filter",
                ButtonKind::Ghost,
                Message::Filter(String::new()),
            )
            .view(p)
    } else {
        let min_width = mode.min_width();
        let table = move |narrow: bool| {
            let rows = records
                .iter()
                .map(|record| alert_row(state, record, mode, p))
                .collect();
            let width = if narrow {
                Length::Fixed(min_width)
            } else {
                Length::Fill
            };
            let mut table = column![alert_header(state, p, mode)].spacing(6);
            if let Some(banner) = mode
                .has_selection()
                .then(|| state.selection_banner())
                .flatten()
            {
                table = table.push(selection_banner(p, banner));
            }
            table = table.push(scroll_list(p, rows));
            if let Some(footer) = list_footer(state, p, mode) {
                table = table.push(footer);
            }
            table.width(width).height(Length::Fill)
        };
        responsive(move |size| {
            if size.width < min_width {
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
    column![filter_bar(state, p, ctx, mode), list]
        .spacing(10)
        .height(Length::Fill)
        .into()
}

fn alert_header<'a>(state: &State, p: Palette, mode: AlertList) -> Element<'a, Message> {
    let mut cells = row![].spacing(10);
    if mode.has_selection() {
        let all = state.all_page_selected();
        let select_all = if state.busy() {
            checkbox::disabled(&p, all, None)
        } else {
            checkbox::checkbox(&p, all, Message::SelectAll)
        };
        cells = cells.push(cell(Length::Fixed(SELECT_WIDTH), select_all));
    }
    for (width, label) in mode.columns() {
        cells = cells.push(cell(width, caption(p, label, None)));
    }
    container(cells.padding(gutter_padding()).align_y(Alignment::Center))
        .width(Length::Fill)
        .into()
}

fn filter_bar<'a>(
    state: &'a State,
    p: Palette,
    ctx: &ViewCtx,
    mode: AlertList,
) -> Element<'a, Message> {
    let mut bar = row![SearchField::new("Filter alerts", &state.filter, Message::Filter).view(p)]
        .spacing(12)
        .align_y(Alignment::Center);
    if mode.has_selection() {
        bar = bar.push(
            toggler(state.unacknowledged_only)
                .label("Unacknowledged only")
                .size(18)
                .text_size(13)
                .on_toggle(Message::UnacknowledgedOnly)
                .style(p.toggler()),
        );
        bar = bar.push(space().width(Length::Fill));
        bar = bar.push(bulk_buttons(state, p, ctx));
    }
    bar.into()
}

fn bulk_buttons<'a>(state: &State, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
    let selected = state.selection_count();
    let ack_count = match state.acknowledge_target() {
        Some(BulkTarget::Ids(ids)) => ids.len(),
        Some(BulkTarget::Matching(_)) => selected,
        None => 0,
    };
    let cancel = state.selection_is_snoozed(now_unix_ms());
    let idle = !state.busy();
    let snooze_label = if cancel { "Cancel snooze" } else { "Snooze" };
    let mut buttons = row![
        action_button(
            p,
            format!("Acknowledge ({})", group_thousands(ack_count)),
            ButtonKind::Ghost,
            (idle && ack_count > 0).then_some(Message::AcknowledgeSelected),
        ),
        action_button(
            p,
            format!("{snooze_label} ({})", group_thousands(selected)),
            ButtonKind::Ghost,
            (idle && selected > 0).then_some(Message::SnoozeSelected),
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if state.confirming && idle {
        buttons = row![
            text(format!(
                "Acknowledge all {} matching alerts?",
                group_thousands(selected)
            ))
            .size(12)
            .color(p.text_secondary),
            action_button(
                p,
                "Confirm",
                ButtonKind::Primary,
                Some(Message::ConfirmAcknowledge),
            ),
            action_button(p, "Cancel", ButtonKind::Ghost, Some(Message::CancelConfirm)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
    } else if selected > 0 {
        buttons = row![
            text(format!("{} selected", group_thousands(selected)))
                .size(12)
                .color(p.text_secondary),
            buttons
        ]
        .spacing(12)
        .align_y(Alignment::Center);
    }
    if let Some(progress) = &state.bulk {
        let status = row![
            Spinner::new().size(SpinnerSize::Small).view(p, ctx.clock),
            text(progress.label()).size(12).color(p.text_secondary),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        buttons = row![status, buttons].spacing(12).align_y(Alignment::Center);
    }
    buttons.into()
}

fn alert_row<'a>(
    state: &'a State,
    record: &'a AlertRecord,
    mode: AlertList,
    p: Palette,
) -> Element<'a, Message> {
    let status = AlertStatus::of(record, now_unix_ms());

    let acknowledged_text = match record.acknowledged_at_unix_ms {
        Some(at) => format!("{} @ {}", acknowledger(record), format_date_time(Some(at))),
        None => UNKNOWN_VALUE.to_owned(),
    };

    let cells: Vec<Element<'a, Message>> = vec![
        cell(
            Length::Fixed(BADGE_WIDTH),
            badge(
                p,
                severity_label(record.severity),
                severity_tone(record.severity),
            ),
        ),
        cell(
            Length::FillPortion(3),
            text(&record.context.summary).size(13).color(p.text),
        ),
        cell(
            Length::Fixed(STATE_WIDTH),
            StatusGlyph::new(status.tone())
                .label(status.label())
                .view(p),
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
    ];
    // The checkbox is a sibling of the clickable surface so ticking never opens the dialog.
    let mut item = ListRow::new(row(cells).spacing(10).align_y(Alignment::Center))
        .padding([4.0, ROW_INSET])
        .on_press(Message::OpenDetail(record.id));
    if mode.has_selection() {
        let selected = state.selection.contains(record.id);
        let id = record.id;
        let tick = if state.busy() {
            checkbox::disabled(&p, selected, None)
        } else {
            checkbox::checkbox(&p, selected, move |on| Message::ToggleSelected(id, on))
        };
        item = item.leading(
            container(cell(Length::Fixed(SELECT_WIDTH - ROW_INSET), tick))
                .padding(Padding::ZERO.left(ROW_INSET)),
        );
    }
    item.view(p)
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
    ListRow::new(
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
    .view(p)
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
    ListRow::new(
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
    .view(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_active_list_has_a_selection_column() {
        assert!(AlertList::Active.has_selection());
        assert!(!AlertList::History.has_selection());
        assert!(AlertList::History.min_width() < AlertList::Active.min_width());
        for mode in [AlertList::Active, AlertList::History] {
            assert!(!mode.columns().iter().any(|(_, l)| *l == "Actions"));
        }
    }

    #[test]
    fn the_pager_shows_for_any_result_and_hides_for_none_and_the_banner_builds() {
        use crate::shell::ctx::AppCtx;
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        let p = Palette::default();
        for mode in [AlertList::Active, AlertList::History] {
            assert!(list_footer(&state, p, mode).is_none());
            state.list_mut(mode).pager.set_total(3);
            assert!(list_footer(&state, p, mode).is_some());
        }
        for banner in [
            Banner::PageSelected {
                rows: 25,
                total: 90,
            },
            Banner::AllMatching { total: 90 },
        ] {
            let _ = selection_banner(p, banner);
        }
    }

    #[test]
    fn the_empty_texts_differ_per_list() {
        assert_eq!(
            AlertList::History.empty_title(),
            "No alerts in the last 90 days"
        );
        assert_eq!(AlertList::Active.empty_title(), "No active alerts");
    }
}
