//! Widgets of the map's history mode: the timeline bar with its window control, the banner
//! above a historical map and the empty state for a time with no recorded connections.

use iced::widget::{column, container, pick_list, row, text};
use iced::{Alignment, Element, Length};

use super::history::{MapHistory, Phase, SnapshotWindow};
use super::{Message, Scrub};
use crate::format::time::{format_absolute_at, LocalOffset};
use crate::kit::empty_state::EmptyState;
use crate::kit::focus_button::focus_button;
use crate::kit::spinner::{Spinner, SpinnerSize};
use crate::kit::time_scrubber;
use crate::kit::tooltip::Tooltip;
use crate::shell::ctx::ViewCtx;
use crate::theme::{ButtonKind, Palette};

const WINDOWS: &[SnapshotWindow] = &SnapshotWindow::ALL;
const LOCATIONS_NOTE: &str = "Locations are as resolved when recorded";

/// The scrubber bar, with the snapshot window choice under it.
pub fn bar<'a>(history: &'a MapHistory, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let scrubber: Element<'a, Message> =
        time_scrubber::view(history.scrubber(), &p, ctx.clock, LocalOffset::current())
            .on_drag(|ms| Message::Scrub(Scrub::Drag(ms)))
            .on_commit(Message::Scrub(Scrub::Commit))
            .on_step(|delta| Message::Scrub(Scrub::Step(delta)))
            .on_live(Message::Scrub(Scrub::Live))
            .on_span(|span| Message::Scrub(Scrub::Span(span)))
            .into();
    let window = pick_list(WINDOWS, Some(history.window()), |window| {
        Message::Scrub(Scrub::Window(window))
    })
    .text_size(12)
    .padding([3, 8])
    .style(p.pick_list())
    .menu_style(p.menu());
    let window = Tooltip::new(
        window,
        "How much traffic before the chosen time the map shows",
    )
    .view(p);
    column![
        scrubber,
        row![
            text("Connections shown for")
                .size(12)
                .color(p.text_secondary),
            window
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ]
    .spacing(6)
    .into()
}

/// What the historical map shows, and its load state; `None` while live.
pub fn banner<'a>(history: &'a MapHistory, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
    if history.is_live() {
        return None;
    }
    let p = ctx.palette;
    let label = history.scrubber().label(LocalOffset::current());
    let mut lines = column![text(format!(
        "Showing connections from {label} ({}). Live traffic is paused here.",
        history.window().phrase()
    ))
    .size(13)
    .color(p.text)]
    .spacing(2);
    if let Some(snapshot) = history.snapshot().filter(|s| s.truncated) {
        lines = lines.push(
            text(format!(
                "Showing the {} busiest of {} servers",
                grouped(snapshot.flows.len()),
                grouped(snapshot.total_endpoints as usize)
            ))
            .size(12)
            .color(p.text_secondary),
        );
    }
    let mut content = row![].spacing(10).align_y(Alignment::Center);
    let mut color = p.info;
    match history.phase() {
        Phase::Idle => {}
        Phase::Loading => {
            content = content.push(Spinner::new().size(SpinnerSize::Small).view(p, ctx.clock));
        }
        Phase::Failed(_) => color = p.danger,
    }
    content = content.push(lines.width(Length::Fill));
    if let Phase::Failed(reason) = history.phase() {
        content = content.push(
            text(format!("Could not load this time: {reason}"))
                .size(12)
                .color(p.danger),
        );
        content = content.push(
            focus_button(p, text("Retry").size(12))
                .padding([3, 10])
                .style(p.button(ButtonKind::Primary))
                .on_press(Message::Scrub(Scrub::Retry)),
        );
    }
    let banner = container(content)
        .padding([8, 12])
        .width(Length::Fill)
        .style(p.tinted(color));
    Some(Tooltip::new(banner, LOCATIONS_NOTE).view(p))
}

/// Shown in place of the map when the chosen time has no recorded connections.
pub fn empty<'a>(history: &'a MapHistory, p: Palette) -> Option<Element<'a, Message>> {
    let snapshot = history.snapshot()?;
    if history.is_live() || *history.phase() != Phase::Idle || !snapshot.flows.is_empty() {
        return None;
    }
    let mut state = EmptyState::new("No connections recorded at this time");
    let before_history = history
        .oldest_ms()
        .filter(|oldest| snapshot.at_unix_ms < *oldest)
        .and_then(|oldest| u64::try_from(oldest).ok());
    if let Some(oldest) = before_history {
        state = state.description(format!(
            "History starts at {}",
            format_absolute_at(oldest, LocalOffset::current())
        ));
    }
    Some(
        container(state.view(p))
            .padding(24)
            .width(Length::Fill)
            .style(p.card())
            .into(),
    )
}

/// `3400` as `3,400`.
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::MapSnapshot;

    use super::*;
    use crate::features::network::client::Failure;
    use crate::features::network::map::located_flow;
    use crate::shell::ctx::AppCtx;

    const NOW: i64 = 1_800_000_000_000 - 1_800_000_000_000 % 86_400_000 + 14 * 3_600_000;
    const MINUTE: i64 = 60_000;

    fn historical(flows: Vec<uplink_proto::network::FlowStat>) -> MapHistory {
        let mut h = MapHistory::default();
        h.pin_for_test(NOW, NOW - 5 * MINUTE, flows);
        h
    }

    fn ctx() -> (tokio::runtime::Runtime, AppCtx) {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        (runtime, ctx)
    }

    #[test]
    fn counts_are_grouped_by_thousands() {
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(2_000), "2,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn the_banner_only_shows_off_live() {
        let (_runtime, app) = ctx();
        let view = ViewCtx::new(&app);
        assert!(banner(&MapHistory::default(), &view).is_none());
        assert!(banner(&historical(Vec::new()), &view).is_some());
    }

    #[test]
    fn loading_and_failed_banners_build() {
        let (_runtime, app) = ctx();
        let view = ViewCtx::new(&app);
        let mut h = historical(vec![located_flow("1.1.1.1", 1.0, 2.0)]);
        h.drag(NOW - 10 * MINUTE);
        let request = h.commit().expect("request");
        assert_eq!(*h.phase(), Phase::Loading);
        assert!(banner(&h, &view).is_some());
        h.on_loaded(request.generation, Err(Failure::NotConnected));
        assert!(matches!(h.phase(), Phase::Failed(_)));
        assert!(banner(&h, &view).is_some());
        let _bar = bar(&h, &view);
    }

    #[test]
    fn a_truncated_snapshot_banner_builds() {
        let (_runtime, app) = ctx();
        let view = ViewCtx::new(&app);
        let mut h = historical(Vec::new());
        h.drag(NOW - 10 * MINUTE);
        let request = h.commit().expect("request");
        h.on_loaded(
            request.generation,
            Ok(MapSnapshot {
                at_unix_ms: request.at_unix_ms,
                window_ms: request.window_ms,
                flows: vec![located_flow("1.1.1.1", 1.0, 2.0)],
                total_endpoints: 3_400,
                truncated: true,
                oldest_unix_ms: None,
            }),
        );
        assert!(banner(&h, &view).is_some());
        assert!(empty(&h, Palette::default()).is_none());
    }

    #[test]
    fn an_empty_snapshot_shows_the_empty_state_but_a_loading_one_keeps_the_map() {
        let mut h = historical(Vec::new());
        assert!(empty(&h, Palette::default()).is_some());
        assert!(empty(&MapHistory::default(), Palette::default()).is_none());
        h.drag(NOW - 10 * MINUTE);
        let _ = h.commit();
        assert!(empty(&h, Palette::default()).is_none());
    }
}
