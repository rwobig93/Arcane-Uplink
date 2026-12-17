//! Shared body of every tile-strip kind: resolves the configured tile ids against the feed and
//! reflows one [`TileState`] per tile into whatever grid suits the window's shape. The kinds
//! differ in their defaults, tile density and which way a tie between grids leans.

use std::collections::HashMap;

use iced::widget::{container, responsive, scrollable, text, Column, Row};
use iced::{Element, Length, Size};
use serde_json::Value;

use super::tile::{TileSize, TileState};
use super::{compact_horizontal, full};
use crate::config::NetworkRateUnit;
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;
use crate::widgets::layout::{Orientation, Overflow, TileFlow, TILE_GAP};
use crate::widgets::lib::feed::FeedState;
use crate::widgets::lib::tile_seed::TileSeeds;
use crate::widgets::lib::tiles::{
    build_tiles_with, resolve_chart_config, resolve_item_colors, resolve_network_selection,
    resolve_tile_ids, ChartConfig, ItemColors,
};

/// The label and value line plus the tile's vertical padding: the part of a tile's height its
/// sparkline does not get.
const TILE_HEADER: f32 = 20.0;
/// Sparkline width over height the reflow aims for; five minutes of history reads best wide.
const CHART_ASPECT: f32 = 2.0;

/// What distinguishes one tile-strip kind from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripSpec {
    pub defaults: &'static [&'static str],
    /// Whether the default set also gets one I/O tile per reported drive.
    pub include_disks: bool,
    /// Which grid wins when a row and a column suit the window equally well.
    pub orientation: Orientation,
    pub size: TileSize,
}

impl StripSpec {
    /// How this kind's tiles reflow.
    pub fn flow(&self) -> TileFlow {
        let min_height = match self.size {
            TileSize::Full => full::TILE_MIN_HEIGHT,
            TileSize::Compact => compact_horizontal::TILE_MIN_HEIGHT,
        };
        TileFlow {
            min_tile: Size::new(self.size.min_width(), min_height),
            header: TILE_HEADER,
            aspect: CHART_ASPECT,
            gap: TILE_GAP,
            orientation: self.orientation,
        }
    }
}

/// Which seed has been merged for which tile list, so a seed is merged once.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SeedMark {
    seed: usize,
    ids: Vec<String>,
}

#[derive(Debug)]
pub struct StripBody {
    spec: StripSpec,
    settings: Value,
    config: ChartConfig,
    colors: ItemColors,
    tiles: Vec<TileState>,
    seeded: Option<SeedMark>,
}

impl StripBody {
    pub fn new(spec: StripSpec, settings: &Value) -> Self {
        Self {
            spec,
            settings: settings.clone(),
            config: resolve_chart_config(settings),
            colors: resolve_item_colors(settings),
            tiles: Vec::new(),
            seeded: None,
        }
    }

    pub fn tiles(&self) -> &[TileState] {
        &self.tiles
    }

    pub fn set_settings(&mut self, settings: &Value) {
        self.settings = settings.clone();
        self.config = resolve_chart_config(settings);
        self.colors = resolve_item_colors(settings);
    }

    /// Rebuilds the tiles from the feed, keeping each tile's history by id.
    pub fn apply(&mut self, feed: &FeedState, unit: NetworkRateUnit, clock: &MotionClock) {
        let snapshot = feed.snapshot.as_deref();
        let ids = resolve_tile_ids(
            self.spec.defaults,
            &self.settings,
            snapshot,
            self.spec.include_disks,
        );
        let selection = resolve_network_selection(&self.settings);
        let values = build_tiles_with(snapshot, &ids, unit, &selection);
        let ts = snapshot.map(|s| s.ts_unix_ms);
        let mut previous: HashMap<String, TileState> = self
            .tiles
            .drain(..)
            .map(|tile| (tile.value().id.clone(), tile))
            .collect();
        for value in values {
            let mut tile = previous
                .remove(&value.id)
                .unwrap_or_else(|| TileState::windowed(value.clone(), self.config));
            tile.set_color(self.colors.get(&value.id).map(|c| c.color()));
            tile.set_value(value, ts, self.config, clock);
            self.tiles.push(tile);
        }

        if let (Some(series), Some(snapshot)) = (&feed.seed, snapshot) {
            let mark = SeedMark {
                seed: std::sync::Arc::as_ptr(series) as usize,
                ids: ids.clone(),
            };
            if self.seeded.as_ref() != Some(&mark) {
                let seeds = TileSeeds::build_with(series, snapshot, &ids, &selection);
                for tile in &mut self.tiles {
                    if let Some(points) = seeds.points_for(&tile.value().id) {
                        tile.merge_seed(points, clock);
                    }
                }
                self.seeded = Some(mark);
            }
        }
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        let p = *palette;
        let clock = *clock;
        if self.tiles.is_empty() {
            return container(
                text("Nothing selected. Open the Items list and pick what to show.")
                    .size(12)
                    .color(p.text_muted),
            )
            .center(Length::Fill)
            .into();
        }
        let size = self.spec.size;
        let flow = self.spec.flow();
        responsive(move |space| {
            let layout = flow.layout(space, self.tiles.len());
            let lines = self.tiles.chunks(layout.columns.max(1)).map(|line| {
                Row::with_children(line.iter().map(|tile| tile.view(size, &p, &clock, pace)))
                    .spacing(TILE_GAP)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            });
            let grid = Column::with_children(lines).spacing(TILE_GAP);
            let bar = || scrollable::Scrollbar::new().width(3).scroller_width(3);
            let direction = match layout.overflow {
                Overflow::None => {
                    return grid.width(Length::Fill).height(Length::Fill).into();
                }
                Overflow::Horizontal => scrollable::Direction::Horizontal(bar()),
                Overflow::Vertical => scrollable::Direction::Vertical(bar()),
            };
            scrollable(
                grid.width(Length::Fixed(layout.content.width))
                    .height(Length::Fixed(layout.content.height)),
            )
            .direction(direction)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(p.scrollable())
            .into()
        })
        .into()
    }
}

impl Animate for StripBody {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.tiles.iter().any(|tile| tile.is_animating(clock))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::widgets::lib::fixtures::{interface, snapshot};

    fn aggregate_in(settings: Value) -> Option<f64> {
        let mut snap = snapshot();
        snap.interfaces = vec![
            interface("eth0", Some(1000.0), Some(10.0)),
            interface("wlan0", Some(500.0), Some(5.0)),
        ];
        let feed = FeedState {
            snapshot: Some(Arc::new(snap)),
            ..FeedState::default()
        };
        let spec = StripSpec {
            defaults: &["network-in"],
            include_disks: false,
            orientation: Orientation::Row,
            size: TileSize::Compact,
        };
        let clock = MotionClock::new(Instant::now(), true);
        let mut body = StripBody::new(spec, &settings);
        body.apply(&feed, NetworkRateUnit::Bits, &clock);
        body.tiles()[0].value().raw
    }

    #[test]
    fn the_aggregate_honours_the_widgets_interface_selection() {
        assert_eq!(
            aggregate_in(json!({ "tiles": ["network-in"] })),
            Some(1500.0)
        );
        assert_eq!(
            aggregate_in(json!({ "tiles": ["network-in"], "networkInterfaces": ["eth0"] })),
            Some(1000.0)
        );
    }
}
