//! Rendering for the software screen.

use iced::widget::{column, container, row, space, text, text_input, Column, Row};
use iced::{Alignment, Element, Length};

use super::client::EVENT_LIMIT;
use super::detail;
use super::lib::calendar::{display_offset, format_short};
use super::lib::reliability_labels::reliability_kind_label;
use super::lib::scope::ScopeRange;
use super::lib::source_labels::source_label;
use super::timeline::{EventLine, ListItem, ReliabilityLine, LIST_LIMIT};
use super::{Availability, ExportTarget, Load, Message, State, INVENTORY_TAB, RELIABILITY_TAB};
use crate::copy;
use crate::features::resources::live::metrics::group_thousands;
use crate::kit::badge::{Badge, Tone};
use crate::kit::context_row::ContextRow;
use crate::kit::empty_state::EmptyState;
use crate::kit::export::ExportButtons;
use crate::kit::form::{chip, small_button};
use crate::kit::list::ListRow;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Panel;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::scroll::ScrollPage;
use crate::kit::search_field::SearchField;
use crate::kit::skeleton::Skeleton;
use crate::kit::table::table;
use crate::kit::tabs::Tabs;
use crate::kit::toggle::toggle;
use crate::kit::uninstall_dialog::{UninstallDialog, UninstallMessage};
use crate::motion::MotionClock;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};
use uplink_host::shell_actions::UrlBuilder;

const SKELETON_ROWS: usize = 6;

pub fn screen<'a>(state: &'a State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let body: Element<'a, Message> = match &state.availability {
        Availability::Loading => skeleton_page(p, ctx.clock),
        Availability::Unavailable(reason) => {
            EmptyState::new(copy::service_needed_singular("Software"))
                .description(reason.clone())
                .view(p)
        }
        Availability::Error(message) => EmptyState::new("Could not load software")
            .description(message.clone())
            .view(p),
        Availability::Ready => {
            let tab = match state.tabs.selected() {
                INVENTORY_TAB => inventory_tab(state, p, ctx.clock),
                RELIABILITY_TAB => reliability_tab(state, p, ctx.clock),
                _ => timeline_tab(state, p, ctx.clock),
            };
            column![
                Tabs::new(&state.tab_items, &state.tabs, Message::Tab).view(p, ctx.clock),
                tab
            ]
            .spacing(12)
            .height(Length::Fill)
            .into()
        }
    };
    column![text("Software").size(22).color(p.text), body]
        .spacing(12)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The record detail and, over it, the uninstall dialog.
pub fn dialog<'a>(state: &'a State, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
    let p = ctx.palette;
    let detail = state.detail.as_ref().map(|open| {
        let urls = UrlBuilder::new(&ctx.config.lookup_providers);
        detail::view(modal::blank(), open, &state.detail_paths, &urls, p)
    });
    let uninstall = state
        .uninstall
        .as_ref()
        .map(|dialog| uninstall_modal(dialog, p));
    modal::layers([detail, uninstall])
}

fn uninstall_modal<'a>(dialog: &'a UninstallDialog, p: Palette) -> Element<'a, Message> {
    Modal::new(
        modal::blank(),
        dialog.body(p).map(Message::Uninstall),
        Message::Uninstall(UninstallMessage::Close),
    )
    .title(dialog.title())
    .footer(dialog.footer(p).map(Message::Uninstall))
    .size(ModalSize::Standard)
    .view(p)
}

fn skeleton_page<'a>(p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    Skeleton::block(Length::Fill, 320.0).view(p, clock)
}

fn skeleton_rows<'a>(p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    let mut rows = Column::new().spacing(8);
    for _ in 0..SKELETON_ROWS {
        rows = rows.push(Skeleton::block(Length::Fill, 20.0).view(p, clock));
    }
    rows.into()
}

fn inventory_tab<'a>(state: &'a State, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    let inventory = &state.inventory;
    let content: Element<'a, Message> = match &state.inventory_load {
        Load::Loading => skeleton_rows(p, clock),
        Load::Error(message) => EmptyState::new("Could not load the package inventory")
            .description(message.clone())
            .view(p),
        Load::Ready => {
            let list: Element<'a, Message> = if inventory.rows().is_empty() {
                let (title, description) = empty_inventory_text(inventory.total());
                EmptyState::new(title).description(description).view(p)
            } else {
                table(
                    inventory.table(),
                    inventory.rows(),
                    inventory.columns(),
                    p,
                    None,
                    Message::Table,
                )
            };
            let count = format!("{} of {} packages", inventory.shown(), inventory.total());
            let export =
                ExportButtons::new(p, |format| Message::Export(ExportTarget::Inventory, format))
                    .enabled(inventory.shown() > 0)
                    .view();
            column![
                filter_bar(state, p),
                container(list).height(Length::Fill),
                row![
                    text(count).size(12).color(p.text_secondary),
                    space().width(Length::Fill),
                    export
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .height(Length::Fill)
            .into()
        }
    };
    Panel::new(content)
        .title("Package inventory")
        .height(Length::Fill)
        .view(p)
}

/// Title and description for an empty package list: nothing collected yet
/// versus everything hidden by the filters.
fn empty_inventory_text(total: usize) -> (&'static str, &'static str) {
    if total == 0 {
        (
            "No packages found yet",
            "The package list fills in after the first scan of this device finishes.",
        )
    } else {
        (
            "No packages match the current filters",
            "Change or clear the filters to see more packages.",
        )
    }
}

fn filter_bar<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let inventory = &state.inventory;
    let labelled = |label: &'static str, input: Element<'a, Message>| -> Element<'a, Message> {
        column![text(label).size(12).color(p.text_secondary), input]
            .spacing(4)
            .into()
    };
    let search = text_input("Name, publisher or version", &inventory.filters().search)
        .on_input(Message::Search)
        .size(13)
        .padding([6, 10])
        .width(260)
        .style(p.text_input());
    let date = |value: &'a str, on_input: fn(String) -> Message| {
        text_input("YYYY-MM-DD", value)
            .on_input(on_input)
            .size(13)
            .padding([6, 10])
            .width(150)
            .style(p.text_input())
    };
    let mut second = row![
        labelled("Search", search.into()),
        labelled(
            "From date (YYYY-MM-DD)",
            date(inventory.date_from(), Message::DateFrom).into()
        ),
        labelled(
            "To date (YYYY-MM-DD)",
            date(inventory.date_to(), Message::DateTo).into()
        ),
    ]
    .spacing(10)
    .align_y(Alignment::End);
    if inventory.filters().is_active() {
        second = second.push(small_button(
            p,
            "Clear filters",
            ButtonKind::Ghost,
            Some(Message::ClearFilters),
        ));
    }

    let chips = inventory.source_choices().into_iter().map(|source| {
        chip(
            p,
            source_label(&source).to_owned(),
            inventory.is_selected(&source),
            Message::ToggleSource(source),
        )
    });
    let sources = Row::with_children(chips)
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap();
    column![second, sources].spacing(8).into()
}

fn reliability_tab<'a>(state: &'a State, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    let reliability = &state.reliability;
    let content: Element<'a, Message> = if !state.reliability_available() {
        EmptyState::new("Reliability records are not available")
            .description(state.reliability_unavailable_text())
            .view(p)
    } else {
        let picker = RangePicker::new(
            TimeRangePreset::UP_TO_30_DAYS,
            Some(reliability.preset()),
            p,
            Message::ReliabilityRange,
        )
        .view();
        let controls = row![
            picker,
            SearchField::new(
                "Application, source, message or detail",
                reliability.search(),
                Message::ReliabilitySearch
            )
            .view(p),
            small_button(
                p,
                "Refresh",
                ButtonKind::Ghost,
                Some(Message::RefreshReliability)
            ),
        ]
        .spacing(14)
        .align_y(Alignment::Center);

        let body: Element<'a, Message> = match &state.reliability_load {
            Load::Loading => skeleton_rows(p, clock),
            Load::Error(message) => EmptyState::new("Could not load reliability records")
                .description(message.clone())
                .view(p),
            Load::Ready => reliability_body(state, p),
        };
        column![controls, kind_chips(state, p), body]
            .spacing(10)
            .height(Length::Fill)
            .into()
    };
    Panel::new(content)
        .title("Reliability history")
        .height(Length::Fill)
        .view(p)
}

fn kind_chips<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let reliability = &state.reliability;
    let chips = reliability.kind_choices().into_iter().map(|kind| {
        chip(
            p,
            reliability_kind_label(kind),
            reliability.is_selected(kind),
            Message::ToggleReliabilityKind(kind),
        )
    });
    Row::with_children(chips)
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap()
        .into()
}

fn reliability_body<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let reliability = &state.reliability;
    let list: Element<'a, Message> = if reliability.rows().is_empty() {
        if reliability.total() == 0 {
            EmptyState::new("No problems recorded in this range")
                .description("Crashes, failures and system problems appear here when they happen.")
                .view(p)
        } else {
            EmptyState::new("No records match the current filters")
                .description("Change the kind or search filters to see more records.")
                .view(p)
        }
    } else {
        table(
            reliability.table(),
            reliability.rows(),
            reliability.columns(),
            p,
            None,
            Message::ReliabilityTable,
        )
    };
    let count = format!(
        "{} of {} events",
        group_thousands(reliability.shown() as u64),
        group_thousands(reliability.total() as u64)
    );
    let export = ExportButtons::new(p, |format| {
        Message::Export(ExportTarget::Reliability, format)
    })
    .enabled(reliability.shown() > 0)
    .view();
    column![
        container(list).height(Length::Fill),
        row![
            text(count).size(12).color(p.text_secondary),
            space().width(Length::Fill),
            export
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(10)
    .height(Length::Fill)
    .into()
}

fn timeline_tab<'a>(state: &'a State, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    let timeline = &state.timeline;
    let reliability_available = state
        .capabilities
        .as_ref()
        .is_some_and(|c| c.reliability_available);

    let picker = RangePicker::new(
        TimeRangePreset::UP_TO_30_DAYS,
        Some(timeline.preset()),
        p,
        Message::Range,
    )
    .view();
    let overlay: Element<'a, Message> = if reliability_available {
        toggle(p, timeline.show_reliability())
            .label("Show crashes and hangs on the chart")
            .size(18)
            .text_size(13)
            .on_toggle(Message::ToggleReliability)
            .into()
    } else {
        text("Crash and hang information is not available because no reliability source on this device could be read.")
        .size(12)
        .color(p.text_muted)
        .into()
    };
    let controls = row![picker, overlay].spacing(18).align_y(Alignment::Center);
    let mut scope_row = Row::new().spacing(10).align_y(Alignment::Center);
    if let Some(scope) = timeline.scope() {
        scope_row = scope_row
            .push(text("Showing only").size(12).color(p.text_secondary))
            .push(chip(
                p,
                format!("{} x", scope.label()),
                true,
                Message::ClearScope,
            ));
        if timeline.outside_history() {
            scope_row = scope_row.push(
                text(format!(
                    "Older activity is outside the {} day history",
                    ScopeRange::history_days()
                ))
                .size(12)
                .color(p.text_muted),
            );
        }
    }

    let body: Element<'a, Message> = match &state.timeline_load {
        Load::Loading => column![
            Skeleton::chart(220.0).view(p, clock),
            Skeleton::text(2).view(p, clock)
        ]
        .spacing(12)
        .into(),
        Load::Error(message) => EmptyState::new("Could not load install events")
            .description(message.clone())
            .view(p),
        Load::Ready => timeline_body(state, p, clock),
    };

    let export = ExportButtons::new(p, |format| Message::Export(ExportTarget::Timeline, format))
        .enabled(timeline.event_count() > 0)
        .view();

    let mut content = column![controls].spacing(12).height(Length::Fill);
    if timeline.scope().is_some() {
        content = content.push(scope_row);
    }
    let content = content.push(body).push(export);
    Panel::new(content)
        .title("Install timeline")
        .height(Length::Fill)
        .view(p)
}

fn timeline_body<'a>(state: &'a State, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
    let timeline = &state.timeline;
    let chart = timeline
        .chart()
        .view(clock, &p)
        .height(220)
        .wheel_zoom(false)
        .on_select(Message::Brushed);

    let mut footer = row![].spacing(10).align_y(Alignment::Center);
    if let Some(selection) = timeline.selection() {
        footer = footer
            .push(
                text(format!(
                    "{} - {}",
                    format_short(selection.start_unix_ms, display_offset()),
                    format_short(selection.end_unix_ms, display_offset())
                ))
                .size(12)
                .color(p.text_secondary),
            )
            .push(small_button(
                p,
                "Clear selection",
                ButtonKind::Ghost,
                Some(Message::ClearSelection),
            ));
    }
    if timeline.show_reliability() && timeline.reliability_len() == 0 {
        footer = footer.push(
            text("No crashes or hangs in this range")
                .size(12)
                .color(p.text_muted),
        );
    }

    if timeline.scope().is_some() && timeline.hit_event_limit() {
        footer = footer.push(
            text(format!(
                "Showing the newest {} changes; older activity for this package may be missing",
                group_thousands(u64::from(EVENT_LIMIT))
            ))
            .size(12)
            .color(p.text_muted),
        );
    }

    column![
        chart,
        timeline.chart().legend(p, Message::ToggleSeries),
        footer,
        details(state, p),
    ]
    .spacing(8)
    .height(Length::Fill)
    .into()
}

fn details<'a>(state: &'a State, p: Palette) -> Element<'a, Message> {
    let timeline = &state.timeline;
    if timeline.list().is_empty() {
        let message = if timeline.all_series_hidden() && timeline.selection_total() > 0 {
            "All series are hidden - select a legend entry to show them"
        } else if timeline.scope().is_some() {
            "No activity for this package in this range"
        } else {
            "No install activity in this range"
        };
        return EmptyState::new(message).view(p);
    }
    let mut list = Column::new().spacing(4).width(Length::Fill);
    for item in timeline.list() {
        list = list.push(match item {
            ListItem::Day(label) => container(text(label.as_str()).size(14).color(p.text))
                .padding([8, 0])
                .into(),
            ListItem::Event(line) => event_row(line, p),
            ListItem::Reliability(line) => reliability_row(line, p),
        });
    }
    if timeline.list_total() > LIST_LIMIT {
        list = list.push(
            text(format!(
                "Showing the newest {LIST_LIMIT} of {} changes. Select part of the chart or choose \
                 a shorter time range to see fewer.",
                group_thousands(timeline.list_total() as u64)
            ))
            .size(12)
            .color(p.text_muted),
        );
    }
    ScrollPage::new(list).view(p)
}

fn event_row<'a>(line: &'a EventLine, p: Palette) -> Element<'a, Message> {
    let time_color = if line.muted {
        p.text_muted
    } else {
        p.text_secondary
    };
    let mut cells = row![
        text(line.time.as_str()).size(12).color(time_color),
        text(line.kind).size(13).color(p.text),
        text(line.package.as_str()).size(13).color(p.text),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if let Some(diff) = &line.diff {
        cells = cells.push(text(diff.as_str()).size(12).color(p.accent));
    }
    let cells = cells
        .push(Badge::new(line.precision).tone(line.precision_tone).view(p))
        .push(text(line.via.as_str()).size(12).color(p.text_muted));
    let index = line.index;
    let row = ListRow::new(cells)
        .on_press(Message::OpenEvent(index))
        .view(p);
    ContextRow::wrap(row, false, move |trigger| {
        Message::EventMenu(index, trigger)
    })
}

fn reliability_row<'a>(line: &'a ReliabilityLine, p: Palette) -> Element<'a, Message> {
    let mut cells = row![
        text(line.time.as_str()).size(12).color(p.text_secondary),
        Badge::new(line.kind).tone(Tone::Danger).view(p),
        text(line.app.as_str()).size(13).color(p.text),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if let Some(message) = &line.message {
        cells = cells.push(text(message.as_str()).size(12).color(p.text_muted));
    }
    let index = line.index;
    let row = ListRow::new(cells)
        .on_press(Message::OpenReliability(index))
        .view(p);
    ContextRow::wrap(row, false, move |trigger| {
        Message::ReliabilityMenu(index, trigger)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_and_reliability_rows_build() {
        let p = Palette::default();
        let event = EventLine {
            index: 0,
            time: "10:00".into(),
            muted: false,
            kind: "Installed",
            package: "pkg".into(),
            diff: Some("1.0 -> 2.0".into()),
            precision: "Exact",
            precision_tone: Tone::Success,
            via: "winget".into(),
        };
        let _ = event_row(&event, p);
        let crash = ReliabilityLine {
            index: 0,
            time: "10:01".into(),
            kind: "Crash",
            app: "app".into(),
            message: Some("boom".into()),
        };
        let _ = reliability_row(&crash, p);
    }

    #[test]
    fn an_empty_inventory_is_not_blamed_on_filters() {
        let (title, _) = empty_inventory_text(0);
        assert_eq!(title, "No packages found yet");
    }

    #[test]
    fn filtered_out_packages_mention_the_filters() {
        let (title, _) = empty_inventory_text(12);
        assert_eq!(title, "No packages match the current filters");
    }
}
