//! Compact horizontal: a single row of key values with tiny sparklines.

use iced::Size;

use super::strip::{StripDirection, StripSpec};
use super::tile::TileSize;
use crate::widgets::layout::{floored, row_min_width};
use crate::widgets::lib::tiles::COMPACT_DEFAULT_TILE_IDS;

/// A compact tile's floor width; also used by the compact vertical kind.
pub const TILE_MIN_WIDTH: f32 = 64.0;
const MIN_HEIGHT: f32 = 64.0;
pub const MIN_SIZE: Size = Size::new(320.0, MIN_HEIGHT);

pub const SPEC: StripSpec = StripSpec {
    defaults: &COMPACT_DEFAULT_TILE_IDS,
    include_disks: false,
    direction: StripDirection::Row,
    size: TileSize::Compact,
};

pub fn min_width_for_tile_count(count: usize) -> f32 {
    row_min_width(count, TILE_MIN_WIDTH)
}

/// The minimum for `tile_count` shown tiles, never below the absolute floor.
pub fn live_min_size(tile_count: usize) -> Size {
    floored(Size::new(min_width_for_tile_count(tile_count), MIN_HEIGHT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_min_size_tracks_the_tile_count() {
        assert_eq!(live_min_size(4), Size::new(284.0, 64.0));
        assert_eq!(live_min_size(6), Size::new(420.0, 64.0));
    }
}
