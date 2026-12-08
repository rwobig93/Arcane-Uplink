//! Network map: the Network screen's endpoint map, fitted to the window. It reads the screen's
//! shared live feed rather than the resource broadcast.

use iced::widget::{container, stack, text};
use iced::{Element, Length, Size};

use crate::config::HomeLocation;
use crate::features::network::lib::live_activity::stale_label;
use crate::features::network::map::EmbeddedMap;
use crate::features::network::LiveSnapshot;
use crate::motion::{FramePace, MotionClock};
use crate::theme::Palette;

/// Small enough to tuck into a corner; the world still reads at this size.
pub const MIN_SIZE: Size = Size::new(200.0, 110.0);
/// A new map opens larger than its minimum.
pub const DEFAULT_SIZE: Size = Size::new(360.0, 180.0);

#[derive(Debug, Default)]
pub struct NetworkMapBody {
    map: EmbeddedMap,
    /// The feed had a view to plot.
    loaded: bool,
    /// Why the map is not current, worded for the window's status badge.
    problem: Option<String>,
}

impl NetworkMapBody {
    /// Plots the live feed's flows; `home` anchors the arcs, which are absent without it.
    pub fn apply(&mut self, live: &LiveSnapshot, home: Option<HomeLocation>) {
        self.problem = if live.is_stale() {
            Some(stale_label(live.problem()))
        } else {
            live.problem().map(str::to_owned)
        };
        match live.view() {
            Some(view) => {
                self.map.set(&view.flows, home);
                self.loaded = true;
            }
            // A feed that never had a view; a later problem never blanks a plotted map.
            None if !self.loaded => self.map.set(&[], home),
            None => {}
        }
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Endpoints are plotted from a received view.
    #[cfg(test)]
    pub fn plotted(&self) -> bool {
        self.loaded && self.map.has_markers()
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        let p = *palette;
        let note = |message: &'static str| {
            container(text(message).size(12).color(p.text_muted)).center(Length::Fill)
        };
        if !self.loaded {
            return note(if self.problem.is_some() {
                "Network data unavailable"
            } else {
                "Loading network data..."
            })
            .into();
        }
        let map = self.map.view(&p, clock.reduced(), pace);
        if self.map.has_markers() {
            return map;
        }
        stack![map, note("No remote servers to plot")].into()
    }
}

#[cfg(test)]
mod tests {
    use uplink_host::ipc::RouteMode;

    use super::*;
    use crate::features::network::map::located_flow;
    use crate::features::network::{live_view_fixture as live_view, SharedLiveFeed};

    #[test]
    fn plots_the_shared_feed_and_keeps_the_map_through_a_problem() {
        let feed = SharedLiveFeed::default();
        let mut body = NetworkMapBody::default();
        body.apply(&feed.snapshot(), None);
        assert!(!body.loaded && body.problem().is_none());

        feed.on_event(
            RouteMode::Agent,
            live_view(vec![located_flow("1.1.1.1", 59.0, 18.0)], 1),
            10,
        );
        body.apply(&feed.snapshot(), None);
        assert!(body.loaded && body.map.has_markers());
        assert!(body.problem().is_none());

        feed.on_degraded("collector stopped".into());
        body.apply(&feed.snapshot(), None);
        assert!(body.map.has_markers(), "the last view stays plotted");
        assert_eq!(
            body.problem(),
            Some(stale_label(Some("collector stopped")).as_str())
        );

        feed.on_event(RouteMode::Agent, live_view(vec![], 2), 12);
        body.apply(&feed.snapshot(), None);
        assert!(!body.map.has_markers() && body.problem().is_none());
    }

    #[test]
    fn a_problem_before_any_view_is_reported_without_a_map() {
        let feed = SharedLiveFeed::default();
        feed.on_error("not connected".into());
        let mut body = NetworkMapBody::default();
        body.apply(&feed.snapshot(), None);
        assert!(!body.loaded);
        assert_eq!(body.problem(), Some("not connected"));
    }
}
