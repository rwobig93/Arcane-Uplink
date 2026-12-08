//! Endpoint map tab: an offline world map with one dot per geolocated endpoint (or region
//! cluster), sized by traffic, and great-circle arcs from the home location. A timeline bar
//! above it replays the recorded connections of an earlier time.

mod arcs;
mod basemap;
mod embedded;
mod endpoints;
mod history;
mod model;
mod projection;
mod timeline;
mod view;

use std::time::Duration;

use iced::widget::column;
use iced::{Element, Point, Size, Subscription, Task, Vector};
use uplink_core::time::now_unix_ms;
use uplink_proto::network::{FlowStat, MapActivity, MapSnapshot};

#[cfg(test)]
pub(crate) use self::embedded::tests::located_flow;
pub(crate) use self::embedded::EmbeddedMap;
use self::history::{MapHistory, SeriesRequest, SnapshotRequest, SnapshotWindow};
use self::model::MapModel;
use self::projection::{ScreenPoint, Viewport};
use self::view::{MapCaches, MapCanvas, MapColors};
use super::client::{Failure, NetworkClient};
use crate::config::HomeLocation;
use crate::kit::time_scrubber::ScrubSpan;
use crate::motion::Animate;
use crate::shell::ctx::{AppCtx, ViewCtx};

/// Zoom per wheel notch.
const WHEEL_ZOOM: f64 = 1.2;
/// Zoom per button press.
const BUTTON_ZOOM: f64 = 1.6;
/// Pause after the last step before the snapshot for that time is requested.
const SETTLE_DELAY: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct State {
    viewport: Viewport,
    caches: MapCaches,
    history: MapHistory,
}

/// What the timeline bar and its window control ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scrub {
    /// The cursor is being dragged to this moment.
    Drag(i64),
    /// The cursor was released.
    Commit,
    /// Whole minutes towards live (positive) or the past.
    Step(i32),
    Live,
    Span(ScrubSpan),
    Window(SnapshotWindow),
    Retry,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// The map was dragged by `delta` pixels on a canvas of `size`.
    Pan {
        delta: Vector,
        size: Size,
    },
    /// Wheel zoom by `lines` notches about `anchor` (canvas-relative).
    Zoom {
        lines: f32,
        anchor: Point,
        size: Size,
    },
    ZoomIn,
    ZoomOut,
    ResetView,
    Scrub(Scrub),
    /// A delayed commit after stepping; ignored when the cursor moved again since.
    Settled(u64),
    SnapshotLoaded {
        generation: u64,
        result: Result<MapSnapshot, Failure>,
    },
    SeriesLoaded {
        request: SeriesRequest,
        result: Result<MapActivity, Failure>,
    },
}

impl State {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &NetworkClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            Message::Scrub(scrub) => self.scrub(scrub, client, ctx),
            Message::Settled(token) if self.history.settled(token) => {
                Self::load(self.history.commit(), client)
            }
            Message::Settled(_) => Task::none(),
            Message::SnapshotLoaded { generation, result } => {
                let next = self.history.on_loaded(generation, result);
                self.history.refresh_bounds(now_unix_ms());
                Self::load(next, client)
            }
            Message::SeriesLoaded { request, result } => {
                self.history.on_series(&request, result, &ctx.clock);
                self.history.refresh_bounds(now_unix_ms());
                Task::none()
            }
            viewport => {
                self.apply(viewport);
                Task::none()
            }
        }
    }

    /// Keeps the bar's range and series current; called once a second while the tab shows.
    pub fn on_tick(&mut self, client: &NetworkClient, now_ms: i64) -> Task<Message> {
        self.history.refresh_bounds(now_ms);
        Self::series(self.history.series_request(now_ms), client)
    }

    fn scrub(&mut self, scrub: Scrub, client: &NetworkClient, ctx: &AppCtx) -> Task<Message> {
        match scrub {
            Scrub::Drag(ms) => {
                self.history.drag(ms);
                Task::none()
            }
            Scrub::Commit => Self::load(self.history.commit(), client),
            Scrub::Step(delta) => {
                let token = self.history.step(delta);
                Task::perform(tokio::time::sleep(SETTLE_DELAY), move |()| {
                    Message::Settled(token)
                })
            }
            Scrub::Live => {
                self.history.go_live();
                Task::none()
            }
            Scrub::Span(span) => {
                let request = self.history.set_span(span, now_unix_ms(), &ctx.clock);
                Self::series(request, client)
            }
            Scrub::Window(window) => Self::load(self.history.set_window(window), client),
            Scrub::Retry => Self::load(self.history.retry(), client),
        }
    }

    fn load(request: Option<SnapshotRequest>, client: &NetworkClient) -> Task<Message> {
        let Some(request) = request else {
            return Task::none();
        };
        Task::perform(
            client.clone().map_snapshot(
                request.at_unix_ms,
                request.window_ms,
                history::SNAPSHOT_LIMIT,
            ),
            move |result| Message::SnapshotLoaded {
                generation: request.generation,
                result,
            },
        )
    }

    fn series(request: Option<SeriesRequest>, client: &NetworkClient) -> Task<Message> {
        let Some(request) = request else {
            return Task::none();
        };
        Task::perform(
            client
                .clone()
                .map_activity(request.range, request.max_points),
            move |result| Message::SeriesLoaded { request, result },
        )
    }

    /// The flows the map plots: `live` while live, else the loaded snapshot.
    pub fn flows<'a>(&'a self, live: &'a [FlowStat]) -> &'a [FlowStat] {
        self.history.flows(live)
    }

    pub fn is_historical(&self) -> bool {
        !self.history.is_live()
    }

    /// Whether anything on the tab is moving: the bar's series or the loading spinner.
    pub fn is_animating(&self, ctx: &AppCtx) -> bool {
        self.history.scrubber().is_animating(&ctx.clock)
            || *self.history.phase() == history::Phase::Loading
    }

    #[cfg(test)]
    pub(crate) fn pin_history(&mut self, now_ms: i64, at_ms: i64, flows: Vec<FlowStat>) {
        self.history.pin_for_test(now_ms, at_ms, flows);
    }

    fn apply(&mut self, message: Message) {
        self.viewport = match message {
            Message::Pan { delta, size } => self.viewport.panned(delta, size),
            Message::Zoom {
                lines,
                anchor,
                size,
            } => self.viewport.zoomed_at(
                WHEEL_ZOOM.powf(f64::from(lines)),
                ScreenPoint::from(anchor),
                size,
            ),
            Message::ZoomIn => self.viewport.zoomed(BUTTON_ZOOM),
            Message::ZoomOut => self.viewport.zoomed(1.0 / BUTTON_ZOOM),
            Message::ResetView => Viewport::home(),
            Message::Scrub(_)
            | Message::Settled(_)
            | Message::SnapshotLoaded { .. }
            | Message::SeriesLoaded { .. } => return,
        };
    }

    /// `live` are the flows plotted while the timeline is at live; `home` anchors the arcs.
    pub fn view<'a>(
        &'a self,
        ctx: &ViewCtx,
        live: &'a [FlowStat],
        home: Option<HomeLocation>,
    ) -> Element<'a, Message> {
        let p = ctx.palette;
        let flows = self.history.flows(live);
        let mut page = column![timeline::bar(&self.history, ctx)].spacing(8);
        if let Some(banner) = timeline::banner(&self.history, ctx) {
            page = page.push(banner);
        }
        if let Some(empty) = timeline::empty(&self.history, p) {
            return page.push(empty).into();
        }
        let model = MapModel::build(flows, home);
        let toolbar = view::toolbar(self.viewport, &model, home.is_some(), p);
        let canvas = MapCanvas::new(
            self,
            model,
            flows,
            MapColors::from_palette(&p),
            ctx.clock.reduced(),
        );
        page.push(toolbar)
            .push(view::framed(canvas.view(), p))
            .into()
    }

    /// The map animates from its own redraw events, so it needs no subscription; kept so the
    /// screen can batch it with the others.
    pub fn subscription(&self, _ctx: &AppCtx) -> Subscription<Message> {
        Subscription::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size::new(800.0, 400.0);

    #[test]
    fn buttons_zoom_and_reset_returns_home() {
        let mut state = State::new();
        state.apply(Message::ZoomIn);
        assert!(state.viewport.zoom() > 1.0);
        state.apply(Message::Pan {
            delta: Vector::new(40.0, 10.0),
            size: SIZE,
        });
        assert!(!state.viewport.is_home());
        state.apply(Message::ResetView);
        assert!(state.viewport.is_home());
    }

    #[test]
    fn wheel_notches_zoom_in_and_back_out() {
        let mut state = State::new();
        let anchor = Point::new(600.0, 120.0);
        state.apply(Message::Zoom {
            lines: 3.0,
            anchor,
            size: SIZE,
        });
        assert!((state.viewport.zoom() - WHEEL_ZOOM.powi(3)).abs() < 1e-9);
        state.apply(Message::Zoom {
            lines: -3.0,
            anchor,
            size: SIZE,
        });
        assert!((state.viewport.zoom() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn scrub_messages_never_touch_the_viewport() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let client = NetworkClient::new(ctx.host.clone());
        let mut state = State::new();
        state.apply(Message::ZoomIn);
        let zoom = state.viewport.zoom();
        let _guard = runtime.enter();
        for scrub in [
            Scrub::Drag(0),
            Scrub::Commit,
            Scrub::Step(-1),
            Scrub::Window(SnapshotWindow::OneHour),
            Scrub::Span(ScrubSpan::Day),
            Scrub::Live,
            Scrub::Retry,
        ] {
            let _ = state.update(Message::Scrub(scrub), &client, &mut ctx);
            assert!((state.viewport.zoom() - zoom).abs() < 1e-12);
        }
    }
}
