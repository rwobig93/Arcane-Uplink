//! The widget kinds this build knows, with everything the windows and the Widgets page need
//! to know about each one. The host keeps `kind` and `settings` opaque; their meaning lives
//! here.

use iced::Size;
use serde_json::{json, Value};

use super::bodies::strip::StripSpec;
use super::bodies::{compact_horizontal, compact_vertical, full, gauges, network_map, per_core};
use super::layout::floored;
use super::lib::tiles::resolve_tile_ids;

/// Width of a strip tile preview in the picker: the label and value take the left half and the
/// sparkline the right half.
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
    NetworkMap,
}

impl WidgetKind {
    /// Picker order: by `order`, then label.
    pub const ALL: [Self; 6] = [
        Self::Full,
        Self::CompactHorizontal,
        Self::CompactVertical,
        Self::PerCore,
        Self::Gauges,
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
            Self::NetworkMap => "A world map of the servers this PC talks to",
        }
    }

    /// Lower sorts first in pickers.
    pub fn order(self) -> u32 {
        match self {
            Self::Full => 100,
            Self::CompactHorizontal => 110,
            Self::CompactVertical | Self::PerCore => 120,
            Self::Gauges => 130,
            Self::NetworkMap => 140,
        }
    }

    /// The smallest usable size.
    pub fn min_size(self) -> Size {
        match self {
            Self::Full => full::MIN_SIZE,
            Self::CompactHorizontal => compact_horizontal::MIN_SIZE,
            Self::CompactVertical => compact_vertical::MIN_SIZE,
            Self::Gauges => gauges::MIN_SIZE,
            Self::PerCore => per_core::MIN_SIZE,
            Self::NetworkMap => network_map::MIN_SIZE,
        }
    }

    /// The size a new widget is created at.
    pub fn default_size(self) -> Size {
        match self {
            Self::NetworkMap => network_map::DEFAULT_SIZE,
            _ => self.min_size(),
        }
    }

    /// The minimum while `tile_count` tiles are shown: tile rows grow with their tile count,
    /// every other kind keeps its static minimum. Never below the absolute floor.
    pub fn live_min_size(self, tile_count: usize) -> Size {
        match self {
            Self::Full => full::live_min_size(tile_count),
            Self::CompactHorizontal => compact_horizontal::live_min_size(tile_count),
            _ => floored(self.min_size()),
        }
    }

    /// The minimum for a widget's settings before any snapshot names its drives and GPU:
    /// every configured tile counts, the untouched default without drives.
    pub fn min_size_for_settings(self, settings: &Value) -> Size {
        let count = self.strip().map_or(0, |spec| {
            resolve_tile_ids(spec.defaults, settings, None, spec.include_disks).len()
        });
        self.live_min_size(count)
    }

    /// Settings of a new widget of this kind.
    pub fn default_settings(self) -> Value {
        match self {
            Self::PerCore | Self::NetworkMap => Value::Null,
            _ => json!({ "tiles": null }),
        }
    }

    pub fn capabilities(self) -> Capabilities {
        let strip_picker = || TilePicker {
            percent_tiles_only: false,
            chart_scale_applies: true,
            preview_size: Size::new(STRIP_PREVIEW_WIDTH, 36.0),
        };
        let tile_picker = match self {
            Self::Full => Some(strip_picker()),
            Self::CompactHorizontal | Self::CompactVertical => Some(strip_picker()),
            Self::Gauges => Some(TilePicker {
                percent_tiles_only: true,
                chart_scale_applies: false,
                preview_size: Size::new(gauges::GAUGE_SIZE, gauges::GAUGE_SIZE),
            }),
            Self::PerCore | Self::NetworkMap => None,
        };
        Capabilities { tile_picker }
    }

    /// The tile-strip layout of this kind, if it is one.
    pub fn strip(self) -> Option<StripSpec> {
        match self {
            Self::Full => Some(full::SPEC),
            Self::CompactHorizontal => Some(compact_horizontal::SPEC),
            Self::CompactVertical => Some(compact_vertical::SPEC),
            Self::Gauges | Self::PerCore | Self::NetworkMap => None,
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
    fn static_kinds_keep_their_minimum_live() {
        assert_eq!(
            WidgetKind::Gauges.min_size_for_settings(&Value::Null),
            gauges::MIN_SIZE
        );
        assert_eq!(
            WidgetKind::CompactVertical.live_min_size(4),
            compact_vertical::MIN_SIZE
        );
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
        assert_eq!(
            map.min_size_for_settings(&Value::Null),
            floored(map.min_size())
        );
        assert_eq!(WidgetKind::ALL.last(), Some(&map));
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
