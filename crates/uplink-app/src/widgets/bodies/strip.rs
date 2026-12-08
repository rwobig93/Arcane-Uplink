//! Shared body of every tile-strip kind: resolves the configured tile ids against the feed and
//! lays out one [`TileState`] per tile as a row (full, compact horizontal) or a column
//! (compact vertical).

use std::collections::HashMap;

use iced::widget::{container, responsive, scrollable, text, Column, Row};
use iced::{Element, Length};
use serde_json::Value;

use super::tile::{TileSize, TileState};
use crate::config::NetworkRateUnit;
use crate::motion::{Animate, FramePace, MotionClock};
use crate::theme::Palette;
use crate::widgets::layout::{column_tile_height, RowLayout, TileArrangement, TILE_GAP};
use crate::widgets::lib::feed::FeedState;
use crate::widgets::lib::tile_seed::TileSeeds;
use crate::widgets::lib::tiles::{
    build_tiles, resolve_chart_config, resolve_item_colors, resolve_tile_ids, ChartConfig,
    ItemColors,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripDirection {
    Row,
    Column,
}

/// What distinguishes one tile-strip kind from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripSpec {
    pub defaults: &'static [&'static str],
    /// Whether the default set also gets one I/O tile per reported drive.
    pub include_disks: bool,
    pub direction: StripDirection,
    pub size: TileSize,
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
        let values = build_tiles(snapshot, &ids, unit);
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
                let seeds = TileSeeds::build(series, snapshot, &ids);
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
        match self.spec.direction {
            StripDirection::Row => responsive(move |space| {
                let arrangement = TileArrangement::for_height(space.height);
                let layout =
                    RowLayout::compute(space.width, self.tiles.len(), size.min_width(), TILE_GAP);
                let width = if layout.scrolls {
                    Length::Fixed(layout.tile_width)
                } else {
                    Length::Fill
                };
                let tiles = self.tiles.iter().map(|tile| {
                    container(tile.view(size, arrangement, &p, &clock, pace))
                        .width(width)
                        .height(Length::Fill)
                        .into()
                });
                let strip = Row::with_children(tiles)
                    .spacing(TILE_GAP)
                    .height(Length::Fill);
                if layout.scrolls {
                    scrollable(strip.width(Length::Fixed(layout.content_width)))
                        .direction(scrollable::Direction::Horizontal(
                            scrollable::Scrollbar::new().width(3).scroller_width(3),
                        ))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(p.scrollable())
                        .into()
                } else {
                    strip.width(Length::Fill).into()
                }
            })
            .into(),
            StripDirection::Column => responsive(move |space| {
                let height = column_tile_height(space.height, self.tiles.len(), TILE_GAP);
                let arrangement = TileArrangement::for_height(height);
                let tiles = self.tiles.iter().map(|tile| {
                    container(tile.view(size, arrangement, &p, &clock, pace))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .into()
                });
                Column::with_children(tiles)
                    .spacing(TILE_GAP)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            })
            .into(),
        }
    }
}

impl Animate for StripBody {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.tiles.iter().any(|tile| tile.is_animating(clock))
    }
}
