//! Endpoint map tab: an offline world map with one dot per geolocated endpoint (or region
//! cluster), sized by traffic, and great-circle arcs from the home location.

mod arcs;
mod basemap;
mod embedded;
mod endpoints;
mod model;
mod projection;
mod view;

use iced::widget::column;
use iced::{Element, Point, Size, Subscription, Task, Vector};
use uplink_proto::network::FlowStat;

#[cfg(test)]
pub(crate) use self::embedded::tests::located_flow;
pub(crate) use self::embedded::EmbeddedMap;
use self::model::MapModel;
use self::projection::{ScreenPoint, Viewport};
use self::view::{MapCaches, MapCanvas, MapColors};
use crate::config::HomeLocation;
use crate::shell::ctx::{AppCtx, ViewCtx};

/// Zoom per wheel notch.
const WHEEL_ZOOM: f64 = 1.2;
/// Zoom per button press.
const BUTTON_ZOOM: f64 = 1.6;

#[derive(Debug, Default)]
pub struct State {
    viewport: Viewport,
    caches: MapCaches,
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
}

impl State {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, message: Message, _ctx: &mut AppCtx) -> Task<Message> {
        self.apply(message);
        Task::none()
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
        };
    }

    /// `flows` are the live flows the endpoints are plotted from; `home` anchors the arcs.
    pub fn view<'a>(
        &'a self,
        ctx: &ViewCtx,
        flows: &'a [FlowStat],
        home: Option<HomeLocation>,
    ) -> Element<'a, Message> {
        let p = ctx.palette;
        let model = MapModel::build(flows, home);
        let toolbar = view::toolbar(self.viewport, &model, home.is_some(), p);
        let canvas = MapCanvas::new(
            self,
            model,
            flows,
            MapColors::from_palette(&p),
            ctx.clock.reduced(),
        );
        column![toolbar, view::framed(canvas.view(), p)]
            .spacing(8)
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
}
