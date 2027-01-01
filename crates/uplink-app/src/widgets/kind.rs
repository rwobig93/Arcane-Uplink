//! The widget kinds this build knows, with everything the windows and the Widgets page need
//! to know about each one. The host keeps `kind` and `settings` opaque; their meaning lives
//! here.

use iced::Size;
use serde_json::{json, Value};

use super::bodies::strip::StripSpec;
use super::bodies::{
    compact_horizontal, compact_vertical, full, gauges, memory_grid, network_map, per_core,
};
use super::layout::floored;

/// Width of a strip tile preview in the picker: room for the label and value over a sparkline.
const STRIP_PREVIEW_WIDTH: f32 = 150.0;

/// Tile picker affordances of a tile-based kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TilePicker {
    /// Offer only percent-shaped tiles (the gauges kind cannot draw anything else).
    pub percent_tiles_only: bool,
    /// Whether the chart-scale choice changes anything this kind draws.
    pub chart_scale_applies: bool,
    /// The box one previewed tile needs, matching what the kind draws.
    pub preview_size: Size,
}

/// What the Widgets page offers for a kind. One table, read by both the editor and previews.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capabilities {
    pub tile_picker: Option<TilePicker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    Full,
    CompactHorizontal,
    CompactVertical,
    Gauges,
    PerCore,
    MemoryGrid,
    NetworkMap,
}

impl WidgetKind {
    /// Picker order: by `order`, then label.
    pub const ALL: [Self; 7] = [
        Self::Full,
        Self::CompactHorizontal,
        Self::CompactVertical,
        Self::PerCore,
        Self::Gauges,
        Self::MemoryGrid,
        Self::NetworkMap,
    ];

    /// The id stored in the widget config.
    pub fn id(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::CompactHorizontal => "compact-horizontal",
            Self::CompactVertical => "compact-vertical",
            Self::Gauges => "gauges",
            Self::PerCore => "per-core",
            Self::MemoryGrid => "memory-grid",
            Self::NetworkMap => "network-map",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "Full strip",
            Self::CompactHorizontal => "Compact (horizontal)",
            Self::CompactVertical => "Compact (vertical)",
            Self::Gauges => "Gauges",
            Self::PerCore => "Per-core load",
            Self::MemoryGrid => "Memory grid",
            Self::NetworkMap => "Network map",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Full => "A horizontal strip of CPU, memory, GPU, network and drive tiles",
            Self::CompactHorizontal => "A single row of key values with tiny sparklines",
            Self::CompactVertical => "The same values stacked in a narrow column",
            Self::Gauges => "Circular gauges for CPU load, memory and GPU load",
            Self::PerCore => "A labelled grid of each CPU core's current load",
            Self::MemoryGrid => "Where RAM goes, as a colour-coded grid with a legend",
            Self::NetworkMap => "A world map of the servers this PC talks to",
        }
    }

    /// Whether an open widget of this kind keeps the shared resource feed running. The memory
    /// grid and the network map draw other data, so the feed would be work they never show.
    pub fn reads_snapshots(self) -> bool {
        !matches!(self, Self::MemoryGrid | Self::NetworkMap)
    }

    /// Whether "Refresh now" has anything to re-read. The network map's data is pushed live.
    pub fn offers_refresh(self) -> bool {
        self != Self::NetworkMap
    }

    /// Lower sorts first in pickers.
    pub fn order(self) -> u32 {
        match self {
            Self::Full => 100,
            Self::CompactHorizontal => 110,
            Self::CompactVertical | Self::PerCore => 120,
            Self::Gauges => 130,
            Self::MemoryGrid => 135,
            Self::NetworkMap => 140,
        }
    }

    /// The smallest usable size, never below the absolute floor. Tile strips reflow and scroll
    /// what no longer fits, so their minimum is one tile whatever the tile count.
    pub fn min_size(self) -> Size {
        floored(match self {
            Self::Full => full::MIN_SIZE,
            Self::CompactHorizontal => compact_horizontal::MIN_SIZE,
            Self::CompactVertical => compact_vertical::MIN_SIZE,
            Self::Gauges => gauges::MIN_SIZE,
            Self::PerCore => per_core::MIN_SIZE,
            Self::MemoryGrid => memory_grid::MIN_SIZE,
            Self::NetworkMap => network_map::MIN_SIZE,
        })
    }

    /// The size a new widget is created at.
    pub fn default_size(self) -> Size {
        match self {
            Self::Full => full::DEFAULT_SIZE,
            Self::CompactHorizontal => compact_horizontal::DEFAULT_SIZE,
            Self::CompactVertical => compact_vertical::DEFAULT_SIZE,
            Self::NetworkMap => network_map::DEFAULT_SIZE,
            Self::MemoryGrid => memory_grid::DEFAULT_SIZE,
            Self::Gauges | Self::PerCore => self.min_size(),
        }
    }

    /// The narrowest window `height` tall that shows `tile_count` tiles without scrolling;
    /// the minimum width for kinds without tiles.
    pub fn fit_width(self, tile_count: usize, height: f32) -> f32 {
        let fitted = self
            .strip()
            .map_or(0.0, |spec| spec.flow().fit_width(tile_count, height));
        fitted.max(self.min_size().width)
    }

    /// Settings of a new widget of this kind.
    pub fn default_settings(self) -> Value {
        match self {
            Self::PerCore | Self::NetworkMap => Value::Null,
            Self::MemoryGrid => memory_grid::MemorySettings::default().to_value(),
            _ => json!({ "tiles": null }),
        }
    }

    pub fn capabilities(self) -> Capabilities {
        let strip_picker = || TilePicker {
            percent_tiles_only: false,
            chart_scale_applies: true,
            preview_size: Size::new(STRIP_PREVIEW_WIDTH, full::TILE_MIN_HEIGHT),
        };
        let tile_picker = match self {
            Self::Full => Some(strip_picker()),
            Self::CompactHorizontal | Self::CompactVertical => Some(strip_picker()),
            Self::Gauges => Some(TilePicker {
                percent_tiles_only: true,
                chart_scale_applies: false,
                preview_size: Size::new(gauges::GAUGE_SIZE, gauges::GAUGE_SIZE),
            }),
            Self::PerCore | Self::MemoryGrid | Self::NetworkMap => None,
        };
        Capabilities { tile_picker }
    }

    /// The tile-strip layout of this kind, if it is one.
    pub fn strip(self) -> Option<StripSpec> {
        match self {
            Self::Full => Some(full::SPEC),
            Self::CompactHorizontal => Some(compact_horizontal::SPEC),
            Self::CompactVertical => Some(compact_vertical::SPEC),
            Self::Gauges | Self::PerCore | Self::MemoryGrid | Self::NetworkMap => None,
        }
    }

    /// Whether a double-click toggles the window between its size and the display width.
    pub fn expands_to_display_width(self) -> bool {
        self == Self::Full
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::bodies::Body;
    use crate::widgets::lib::feed::FeedState;

    #[test]
    fn ids_round_trip_and_match_the_host_kind_rules() {
        for kind in WidgetKind::ALL {
            assert_eq!(WidgetKind::from_id(kind.id()), Some(kind));
            assert!(kind
                .id()
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        }
        assert_eq!(WidgetKind::from_id("summary"), None);
    }

    #[test]
    fn all_is_sorted_by_order_then_label() {
        let mut sorted = WidgetKind::ALL;
        sorted.sort_by(|a, b| a.order().cmp(&b.order()).then(a.label().cmp(b.label())));
        assert_eq!(sorted, WidgetKind::ALL);
    }

    #[test]
    fn a_kind_without_a_tile_picker_offers_none() {
        assert!(WidgetKind::PerCore.capabilities().tile_picker.is_none());
        let gauges = WidgetKind::Gauges.capabilities().tile_picker.unwrap();
        assert!(gauges.percent_tiles_only && !gauges.chart_scale_applies);
        let full = WidgetKind::Full.capabilities().tile_picker.unwrap();
        assert_eq!(full.preview_size.width, 150.0);
        assert_eq!(full.preview_size.height, 36.0);
        assert_eq!(gauges.preview_size.width, gauges::GAUGE_SIZE);
        assert_eq!(gauges.preview_size.height, gauges::GAUGE_SIZE);
    }

    #[test]
    fn minimums_come_from_the_kinds_and_respect_the_floor() {
        assert_eq!(WidgetKind::Gauges.min_size(), gauges::MIN_SIZE);
        assert_eq!(WidgetKind::Full.min_size(), full::MIN_SIZE);
        assert_eq!(
            WidgetKind::CompactVertical.min_size(),
            compact_vertical::MIN_SIZE
        );
        for kind in WidgetKind::ALL {
            assert_eq!(kind.min_size(), floored(kind.min_size()), "{kind:?}");
        }
    }

    #[test]
    fn the_fit_width_follows_the_tile_count_and_height() {
        let full = WidgetKind::Full;
        assert_eq!(full.fit_width(10, 48.0), 852.0);
        assert_eq!(full.fit_width(10, 88.0), 432.0);
        assert_eq!(full.fit_width(0, 48.0), full.min_size().width);
        let gauges = WidgetKind::Gauges;
        assert_eq!(gauges.fit_width(3, 80.0), gauges.min_size().width);
    }

    #[test]
    fn every_kind_opens_at_least_at_its_minimum() {
        for kind in WidgetKind::ALL {
            let (default, min) = (kind.default_size(), kind.min_size());
            assert!(
                default.width >= min.width && default.height >= min.height,
                "{kind:?}"
            );
        }
        let map = WidgetKind::NetworkMap;
        assert!(map.default_size().width > map.min_size().width);
        assert!(map.default_size().height > map.min_size().height);
    }

    #[test]
    fn the_network_map_is_a_plain_kind_without_tiles_or_settings() {
        let map = WidgetKind::from_id("network-map").expect("known");
        assert_eq!(map, WidgetKind::NetworkMap);
        assert_eq!(map.label(), "Network map");
        assert_eq!(map.default_settings(), Value::Null);
        assert!(map.capabilities().tile_picker.is_none());
        assert!(map.strip().is_none());
        assert!(!map.expands_to_display_width());
        assert_eq!(WidgetKind::ALL.last(), Some(&map));
    }

    #[test]
    fn every_kind_that_shows_the_feed_keeps_it_running() {
        let feed = FeedState {
            problem: Some("feed".into()),
            ..FeedState::default()
        };
        let mut idle = Vec::new();
        for kind in WidgetKind::ALL {
            let shows_feed = Body::new(kind.id(), &kind.default_settings())
                .problem(&feed)
                .is_some();
            assert!(
                !shows_feed || kind.reads_snapshots(),
                "{kind:?} gets no data"
            );
            if !kind.reads_snapshots() {
                idle.push(kind);
            }
        }
        assert_eq!(idle, [WidgetKind::MemoryGrid, WidgetKind::NetworkMap]);
    }

    #[test]
    fn the_memory_grid_is_a_plain_kind_with_both_legend_options_on() {
        let kind = WidgetKind::from_id("memory-grid").expect("known");
        assert_eq!(kind, WidgetKind::MemoryGrid);
        assert_eq!(kind.label(), "Memory grid");
        assert_eq!(
            kind.default_settings(),
            json!({ "showPercent": true, "showValue": true })
        );
        assert!(kind.capabilities().tile_picker.is_none());
        assert!(kind.strip().is_none());
        assert!(!kind.expands_to_display_width());
        assert_eq!(kind.default_size(), memory_grid::DEFAULT_SIZE);
    }

    #[test]
    fn default_settings_parse_as_tile_settings_for_tile_kinds() {
        use crate::widgets::lib::tiles::TileSettings;
        for kind in WidgetKind::ALL {
            let parsed = TileSettings::parse(&kind.default_settings());
            assert_eq!(parsed.is_some(), kind.capabilities().tile_picker.is_some());
        }
    }
}
