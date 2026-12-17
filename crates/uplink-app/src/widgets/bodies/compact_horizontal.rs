//! Compact horizontal: key values with tiny sparklines. Opens as a single row and reflows into
//! a grid as the window is resized.

use iced::Size;

use super::strip::StripSpec;
use super::tile::TileSize;
use crate::widgets::layout::{Orientation, CHROME_HEIGHT, CHROME_WIDTH};
use crate::widgets::lib::tiles::COMPACT_DEFAULT_TILE_IDS;

/// A compact tile's floor width; also used by the compact vertical kind.
pub const TILE_MIN_WIDTH: f32 = 64.0;
/// The label and value line over a sparkline about 13 px tall; also used by the compact
/// vertical kind.
pub const TILE_MIN_HEIGHT: f32 = 32.0;
/// One tile in the frame; tiles that no longer fit scroll.
pub const MIN_SIZE: Size = Size::new(
    TILE_MIN_WIDTH + CHROME_WIDTH,
    TILE_MIN_HEIGHT + CHROME_HEIGHT,
);
/// A new widget opens as one row of the four default tiles.
pub const DEFAULT_SIZE: Size = Size::new(320.0, 64.0);

pub const SPEC: StripSpec = StripSpec {
    defaults: &COMPACT_DEFAULT_TILE_IDS,
    include_disks: false,
    orientation: Orientation::Row,
    size: TileSize::Compact,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_minimum_is_one_tile_in_the_frame() {
        assert_eq!(MIN_SIZE, Size::new(80.0, 44.0));
        assert_eq!(SPEC.flow().min_window(), MIN_SIZE);
    }

    #[test]
    fn the_four_defaults_open_as_a_row() {
        let inside = Size::new(
            DEFAULT_SIZE.width - CHROME_WIDTH,
            DEFAULT_SIZE.height - CHROME_HEIGHT,
        );
        let layout = SPEC.flow().layout(inside, COMPACT_DEFAULT_TILE_IDS.len());
        assert_eq!((layout.rows, layout.columns), (1, 4));
    }
}
