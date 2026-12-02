//! Full strip: one horizontal row of CPU, memory, GPU, network and drive tiles that stretches
//! with the window.

use iced::Size;

use super::strip::{StripDirection, StripSpec};
use super::tile::TileSize;
use crate::widgets::layout::{floored, row_min_width};
use crate::widgets::lib::tiles::FULL_DEFAULT_TILE_IDS;

/// A full tile's floor width in its 4 px-gap row.
pub const TILE_MIN_WIDTH: f32 = 88.0;
/// Margin above the bare arithmetic, kept from the original derivation (10 tiles -> 940).
const WIDTH_MARGIN: f32 = 8.0;
/// Height of 12 px chrome plus a 36 px tile row: under the 68 px threshold, so tiles use the
/// side-by-side layout.
const MIN_HEIGHT: f32 = 48.0;
/// Ten tiles (the eight defaults plus two drives); the size a new widget is created at.
pub const MIN_SIZE: Size = Size::new(940.0, MIN_HEIGHT);

pub const SPEC: StripSpec = StripSpec {
    defaults: &FULL_DEFAULT_TILE_IDS,
    include_disks: true,
    direction: StripDirection::Row,
    size: TileSize::Full,
};

/// Minimum width for a full strip showing exactly `count` tiles.
pub fn min_width_for_tile_count(count: usize) -> f32 {
    row_min_width(count, TILE_MIN_WIDTH) + WIDTH_MARGIN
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
        assert_eq!(live_min_size(1), Size::new(112.0, 48.0));
        assert_eq!(live_min_size(5), Size::new(480.0, 48.0));
        assert_eq!(live_min_size(10), Size::new(940.0, 48.0));
        assert_eq!(live_min_size(10), MIN_SIZE);
    }

    #[test]
    fn an_empty_strip_keeps_the_absolute_floor() {
        assert_eq!(live_min_size(0), Size::new(80.0, 48.0));
    }
}
