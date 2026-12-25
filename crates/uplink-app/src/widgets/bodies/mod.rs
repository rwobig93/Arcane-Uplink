//! Widget bodies: what each kind draws from the feed, plus the single-tile previews the
//! Widgets page shows in its tile picker.

pub mod compact_horizontal;
pub mod compact_vertical;
pub mod full;
pub mod gauges;
pub mod memory_grid;
pub mod network_map;
pub mod per_core;
pub mod strip;
pub mod tile;

use iced::widget::{container, text};
use iced::{Color, Element, Length};
use serde_json::Value;

use self::gauges::{GaugeTile, GaugesBody};
use self::memory_grid::{MemoryGridBody, MemoryReading};
use self::network_map::NetworkMapBody;
use self::per_core::PerCoreBody;
use self::strip::StripBody;
use self::tile::{TileSize, TileState};
use super::kind::WidgetKind;
use crate::config::{HomeLocation, NetworkRateUnit};
use crate::features::network::LiveSnapshot;
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;
use crate::widgets::lib::feed::FeedState;
use crate::widgets::lib::tiles::{ChartConfig, TileValue};

/// The body of one widget window.
#[derive(Debug)]
pub enum Body {
    Strip(StripBody),
    Gauges(GaugesBody),
    PerCore(Box<PerCoreBody>),
    MemoryGrid(Box<MemoryGridBody>),
    NetworkMap(Box<NetworkMapBody>),
    /// A kind this build does not know (e.g. written by a newer build).
    Unknown(String),
}

impl Body {
    pub fn new(kind: &str, settings: &Value) -> Self {
        let Some(known) = WidgetKind::from_id(kind) else {
            return Self::Unknown(kind.to_owned());
        };
        match (known, known.strip()) {
            (_, Some(spec)) => Self::Strip(StripBody::new(spec, settings)),
            (WidgetKind::Gauges, None) => Self::Gauges(GaugesBody::new(settings)),
            (WidgetKind::PerCore, None) => Self::PerCore(Box::default()),
            (WidgetKind::MemoryGrid, None) => {
                Self::MemoryGrid(Box::new(MemoryGridBody::new(settings)))
            }
            (WidgetKind::NetworkMap, None) => Self::NetworkMap(Box::default()),
            (
                WidgetKind::Full | WidgetKind::CompactHorizontal | WidgetKind::CompactVertical,
                None,
            ) => Self::Unknown(kind.to_owned()),
        }
    }

    pub fn set_settings(&mut self, settings: &Value) {
        match self {
            Self::Strip(body) => body.set_settings(settings),
            Self::Gauges(body) => body.set_settings(settings),
            Self::MemoryGrid(body) => body.set_settings(settings),
            Self::PerCore(_) | Self::NetworkMap(_) | Self::Unknown(_) => {}
        }
    }

    /// Tiles a tile strip currently shows; `None` for other bodies.
    pub fn tile_count(&self) -> Option<usize> {
        match self {
            Self::Strip(body) => Some(body.tiles().len()),
            _ => None,
        }
    }

    /// Re-derives everything shown from the current feed.
    pub fn apply(&mut self, feed: &FeedState, unit: NetworkRateUnit, clock: &MotionClock) {
        match self {
            Self::Strip(body) => body.apply(feed, unit, clock),
            Self::Gauges(body) => body.apply(feed, unit, clock),
            Self::PerCore(body) => body.apply(feed, clock),
            Self::MemoryGrid(_) | Self::NetworkMap(_) | Self::Unknown(_) => {}
        }
    }

    /// Takes a memory reading or why there is none; only the memory grid draws it.
    pub fn apply_memory(&mut self, reading: &Result<MemoryReading, String>, clock: &MotionClock) {
        if let Self::MemoryGrid(body) = self {
            body.apply(reading, clock);
        }
    }

    /// Whether this body draws the on-demand memory breakdown.
    pub fn reads_memory(&self) -> bool {
        matches!(self, Self::MemoryGrid(_))
    }

    /// Takes the Network screen's live feed; only the network map reads it.
    pub fn apply_network(&mut self, live: &LiveSnapshot, home: Option<HomeLocation>) {
        if let Self::NetworkMap(body) = self {
            body.apply(live, home);
        }
    }

    /// Whether this body draws from the Network screen's live feed.
    pub fn reads_network(&self) -> bool {
        matches!(self, Self::NetworkMap(_))
    }

    /// The problem the window badges: the live network feed's for the map, the memory
    /// request's for the memory grid, the resource feed's for every other body.
    pub fn problem<'a>(&'a self, feed: &'a FeedState) -> Option<&'a str> {
        match self {
            Self::NetworkMap(body) => body.problem(),
            Self::MemoryGrid(body) => body.problem(),
            _ => feed.problem.as_deref(),
        }
    }

    /// `pace` makes eased parts redraw their own window instead of waiting for app frames.
    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        match self {
            Self::Strip(body) => body.view(palette, clock, pace),
            Self::Gauges(body) => body.view(palette, clock, pace),
            Self::PerCore(body) => body.view(palette, clock, pace),
            Self::MemoryGrid(body) => body.view(palette, clock, pace),
            Self::NetworkMap(body) => body.view(palette, clock, pace),
            Self::Unknown(kind) => container(
                text(format!("Unknown widget type \"{kind}\""))
                    .size(12)
                    .color(palette.text_muted),
            )
            .center(Length::Fill)
            .into(),
        }
    }
}

impl Animate for Body {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        match self {
            Self::Strip(body) => body.is_animating(clock),
            Self::Gauges(body) => body.is_animating(clock),
            Self::PerCore(body) => body.is_animating(clock),
            Self::MemoryGrid(body) => body.is_animating(clock),
            // The map paces its own window while arcs grow in.
            Self::NetworkMap(_) | Self::Unknown(_) => false,
        }
    }
}

/// One selected tile drawn the way its kind draws it in the window - a strip tile at the
/// kind's density or a gauge ring - for the Widgets page tile picker. Size the box with the
/// kind's `TilePicker::preview_size`.
#[derive(Debug)]
pub enum TilePreview {
    Strip { tile: TileState, size: TileSize },
    Gauge(GaugeTile),
}

impl TilePreview {
    /// `None` for kinds without a tile picker. `color` is the item colour, if one was chosen.
    pub fn new(
        kind: WidgetKind,
        tile: TileValue,
        config: ChartConfig,
        color: Option<Color>,
    ) -> Option<Self> {
        kind.capabilities().tile_picker?;
        Some(match kind.strip() {
            Some(spec) => {
                let mut state = TileState::new(tile, config);
                state.set_color(color);
                Self::Strip {
                    tile: state,
                    size: spec.size,
                }
            }
            None => Self::Gauge(GaugeTile::new(tile, color)),
        })
    }

    /// Takes a new item colour; `None` returns to the default colour.
    pub fn set_color(&mut self, color: Option<Color>, clock: &MotionClock) {
        match self {
            Self::Strip { tile, .. } => tile.set_color(color),
            Self::Gauge(gauge) => gauge.set_color(color, clock),
        }
    }

    /// Takes a new tile value (e.g. the chart scale or the example snapshot changed).
    pub fn set(&mut self, tile: TileValue, config: ChartConfig, clock: &MotionClock) {
        match self {
            Self::Strip { tile: state, .. } => state.set_value(tile, None, config, clock),
            Self::Gauge(gauge) => gauge.set(tile, clock),
        }
    }

    /// Eases on the Widgets page's own frames.
    pub fn view<'a, M: 'a>(&'a self, palette: &Palette, clock: &MotionClock) -> Element<'a, M> {
        match self {
            Self::Strip { tile, size } => tile.view(*size, palette, clock, None),
            Self::Gauge(gauge) => gauge.view(palette, clock, None),
        }
    }
}

impl Animate for TilePreview {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        match self {
            Self::Strip { tile, .. } => tile.is_animating(clock),
            Self::Gauge(gauge) => gauge.is_animating(clock),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_known_kind_gets_its_own_body() {
        let body = |kind: WidgetKind| Body::new(kind.id(), &kind.default_settings());
        assert!(matches!(body(WidgetKind::NetworkMap), Body::NetworkMap(_)));
        assert!(matches!(body(WidgetKind::PerCore), Body::PerCore(_)));
        assert!(matches!(body(WidgetKind::Gauges), Body::Gauges(_)));
        assert!(matches!(body(WidgetKind::MemoryGrid), Body::MemoryGrid(_)));
        for kind in [
            WidgetKind::Full,
            WidgetKind::CompactHorizontal,
            WidgetKind::CompactVertical,
        ] {
            assert!(matches!(body(kind), Body::Strip(_)), "{kind:?}");
        }
        assert!(matches!(
            Body::new("network-graph", &json!({ "tiles": null })),
            Body::Unknown(kind) if kind == "network-graph"
        ));
    }

    #[test]
    fn only_the_network_map_reads_the_live_network_feed_and_badges_its_problem() {
        let feed = FeedState {
            problem: Some("resources offline".into()),
            ..FeedState::default()
        };
        let map = Body::new("network-map", &Value::Null);
        assert!(map.reads_network());
        assert_eq!(
            map.problem(&feed),
            None,
            "the resource feed is not the map's"
        );
        let per_core = Body::new("per-core", &Value::Null);
        assert!(!per_core.reads_network());
        assert_eq!(per_core.problem(&feed), Some("resources offline"));
    }
}
