//! Full strip: CPU, memory, GPU, network and drive tiles. Opens as one wide row and reflows into
//! a grid as the window is resized.

use iced::Size;

use super::strip::StripSpec;
use super::tile::TileSize;
use crate::widgets::layout::{Orientation, CHROME_HEIGHT, CHROME_WIDTH};
use crate::widgets::lib::tiles::FULL_DEFAULT_TILE_IDS;

/// The narrowest a full tile gets: the value plus a few characters of its label.
pub const TILE_MIN_WIDTH: f32 = 80.0;
/// The label and value line over a sparkline about 15 px tall.
pub const TILE_MIN_HEIGHT: f32 = 36.0;
/// One tile in the frame; tiles that no longer fit scroll.
pub const MIN_SIZE: Size = Size::new(
    TILE_MIN_WIDTH + CHROME_WIDTH,
    TILE_MIN_HEIGHT + CHROME_HEIGHT,
);
/// A new widget opens as one row of ten tiles (the eight defaults plus two drives).
pub const DEFAULT_SIZE: Size = Size::new(940.0, TILE_MIN_HEIGHT + CHROME_HEIGHT);

pub const SPEC: StripSpec = StripSpec {
    defaults: &FULL_DEFAULT_TILE_IDS,
    include_disks: true,
    orientation: Orientation::Row,
    size: TileSize::Full,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::layout::Overflow;

    #[test]
    fn the_minimum_is_one_tile_in_the_frame() {
        assert_eq!(MIN_SIZE, Size::new(96.0, 48.0));
        assert_eq!(SPEC.flow().min_window(), MIN_SIZE);
    }

    #[test]
    fn ten_tiles_fit_the_default_size_in_one_row() {
        let inside = Size::new(
            DEFAULT_SIZE.width - CHROME_WIDTH,
            DEFAULT_SIZE.height - CHROME_HEIGHT,
        );
        let layout = SPEC.flow().layout(inside, 10);
        assert_eq!((layout.rows, layout.columns), (1, 10));
        assert_eq!(layout.overflow, Overflow::None);
    }
}
