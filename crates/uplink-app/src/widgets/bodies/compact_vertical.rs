//! Compact vertical: the compact values. Opens as a narrow column and reflows into a grid as
//! the window is resized.

use iced::Size;

use super::strip::StripSpec;
use super::tile::TileSize;
use crate::widgets::lib::tiles::COMPACT_DEFAULT_TILE_IDS;

/// Same tiles as the compact horizontal kind, so the same floor.
pub const MIN_SIZE: Size = super::compact_horizontal::MIN_SIZE;
/// A new widget opens as a column of the four default tiles.
pub const DEFAULT_SIZE: Size = Size::new(140.0, 260.0);

pub const SPEC: StripSpec = StripSpec {
    defaults: &COMPACT_DEFAULT_TILE_IDS,
    include_disks: false,
    orientation: crate::widgets::layout::Orientation::Column,
    size: TileSize::Compact,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::layout::{CHROME_HEIGHT, CHROME_WIDTH};

    #[test]
    fn the_four_defaults_open_as_a_column() {
        let inside = Size::new(
            DEFAULT_SIZE.width - CHROME_WIDTH,
            DEFAULT_SIZE.height - CHROME_HEIGHT,
        );
        let layout = SPEC.flow().layout(inside, COMPACT_DEFAULT_TILE_IDS.len());
        assert_eq!((layout.rows, layout.columns), (4, 1));
    }
}
