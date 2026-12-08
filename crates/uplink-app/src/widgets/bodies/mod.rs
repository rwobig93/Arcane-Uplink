//! Widget bodies: what each kind draws from the feed, plus the single-tile previews the
//! Widgets page shows in its tile picker.

pub mod compact_horizontal;
pub mod compact_vertical;
pub mod full;
pub mod gauges;
pub mod per_core;
pub mod strip;
pub mod tile;

use iced::widget::{container, text};
use iced::{Color, Element, Length};
use serde_json::Value;

use self::gauges::{GaugeTile, GaugesBody};
use self::per_core::PerCoreBody;
use self::strip::StripBody;
use self::tile::{TileSize, TileState};
use super::kind::WidgetKind;
use super::layout::TileArrangement;
use crate::config::NetworkRateUnit;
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
    /// A kind this build does not know (e.g. written by a newer build).
    Unknown(String),
}

impl Body {
    pub fn new(kind: &str, settings: &Value) -> Self {
        match WidgetKind::from_id(kind) {
            Some(kind) => match kind.strip() {
                Some(spec) => Self::Strip(StripBody::new(spec, settings)),
                None if kind == WidgetKind::Gauges => Self::Gauges(GaugesBody::new(settings)),
                None => Self::PerCore(Box::default()),
            },
            None => Self::Unknown(kind.to_owned()),
        }
    }

    pub fn set_settings(&mut self, settings: &Value) {
        match self {
            Self::Strip(body) => body.set_settings(settings),
            Self::Gauges(body) => body.set_settings(settings),
            Self::PerCore(_) | Self::Unknown(_) => {}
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
            Self::Unknown(_) => {}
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
            Self::Unknown(_) => false,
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
            Self::Strip { tile, size } => {
                tile.view(*size, TileArrangement::SideBySide, palette, clock, None)
            }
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
