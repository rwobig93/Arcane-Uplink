//! Pure layout rules of the widget windows, kept apart from the views so they can be tested.

use iced::Size;
use uplink_host::widgets::config::WidgetGeometry;

/// Space between tiles.
pub const TILE_GAP: f32 = 4.0;
/// The frame's horizontal chrome (1 px border + 7 px padding per side).
pub const CHROME_WIDTH: f32 = 16.0;
/// The frame's vertical chrome (1 px border + 5 px padding per side).
pub const CHROME_HEIGHT: f32 = 12.0;
/// Frame border width; the padding is the rest of the chrome.
pub const FRAME_BORDER: f32 = 1.0;
/// Tallest tile that still lays out name and value on the left with the sparkline on the right.
/// Above it, a tile stacks name, sparkline and value.
pub const SIDE_BY_SIDE_MAX_HEIGHT: f32 = 68.0;

/// The frame padding that, with [`FRAME_BORDER`], adds up to the chrome constants.
pub fn frame_padding() -> iced::Padding {
    iced::Padding {
        top: CHROME_HEIGHT / 2.0 - FRAME_BORDER,
        bottom: CHROME_HEIGHT / 2.0 - FRAME_BORDER,
        left: CHROME_WIDTH / 2.0 - FRAME_BORDER,
        right: CHROME_WIDTH / 2.0 - FRAME_BORDER,
    }
}

/// How a tile arranges its label, value and sparkline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileArrangement {
    /// Label above the sparkline, value below.
    Stacked,
    /// Label and value on the left half, sparkline on the right half.
    SideBySide,
}

impl TileArrangement {
    pub fn for_height(height: f32) -> Self {
        if height <= SIDE_BY_SIDE_MAX_HEIGHT {
            Self::SideBySide
        } else {
            Self::Stacked
        }
    }
}

/// One horizontal, non-wrapping row of equal tiles: they stretch to share the width evenly
/// and never shrink below `min_tile`; below that the row keeps the minimum and scrolls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowLayout {
    pub tile_width: f32,
    pub content_width: f32,
    pub scrolls: bool,
}

impl RowLayout {
    pub fn compute(available: f32, count: usize, min_tile: f32, gap: f32) -> Self {
        if count == 0 {
            return Self {
                tile_width: 0.0,
                content_width: 0.0,
                scrolls: false,
            };
        }
        let gaps = (count - 1) as f32 * gap;
        let minimum = count as f32 * min_tile + gaps;
        if available + f32::EPSILON >= minimum {
            Self {
                tile_width: (available - gaps) / count as f32,
                content_width: available,
                scrolls: false,
            }
        } else {
            Self {
                tile_width: min_tile,
                content_width: minimum,
                scrolls: true,
            }
        }
    }
}

/// Height of each tile in a column of `count` tiles sharing `available` height.
pub fn column_tile_height(available: f32, count: usize, gap: f32) -> f32 {
    if count == 0 {
        return available;
    }
    ((available - (count - 1) as f32 * gap) / count as f32).max(0.0)
}

/// Width a row of `count` tiles of `min_tile` needs, including the frame chrome.
pub fn row_min_width(count: usize, min_tile: f32) -> f32 {
    count as f32 * min_tile + count.saturating_sub(1) as f32 * TILE_GAP + CHROME_WIDTH
}

/// Raises `size` to the absolute floor every widget window keeps.
pub fn floored(size: Size) -> Size {
    let (width, height) = WidgetGeometry::effective_min(None);
    Size::new(size.width.max(width as f32), size.height.max(height as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_row_stretches_every_tile_evenly() {
        let layout = RowLayout::compute(1400.0 - CHROME_WIDTH, 10, 88.0, TILE_GAP);
        assert!(!layout.scrolls);
        let expected = (1400.0 - CHROME_WIDTH - 9.0 * TILE_GAP) / 10.0;
        assert!((layout.tile_width - expected).abs() < 1e-3);
        assert!(layout.tile_width > 88.0);
        let total = layout.tile_width * 10.0 + 9.0 * TILE_GAP;
        assert!((total - (1400.0 - CHROME_WIDTH)).abs() < 1e-3);
    }

    #[test]
    fn a_row_below_its_minimum_keeps_the_tile_floor_and_scrolls() {
        let layout = RowLayout::compute(600.0, 10, 88.0, TILE_GAP);
        assert!(layout.scrolls);
        assert_eq!(layout.tile_width, 88.0);
        assert_eq!(layout.content_width, 10.0 * 88.0 + 9.0 * TILE_GAP);
    }

    #[test]
    fn exactly_the_minimum_fits_without_scrolling() {
        let minimum = 10.0 * 88.0 + 9.0 * TILE_GAP;
        let layout = RowLayout::compute(minimum, 10, 88.0, TILE_GAP);
        assert!(!layout.scrolls);
        assert!((layout.tile_width - 88.0).abs() < 1e-3);
    }

    #[test]
    fn an_empty_row_is_empty() {
        assert_eq!(
            RowLayout::compute(500.0, 0, 88.0, TILE_GAP).content_width,
            0.0
        );
    }

    #[test]
    fn tiles_switch_to_side_by_side_at_68_px() {
        assert_eq!(
            TileArrangement::for_height(36.0),
            TileArrangement::SideBySide
        );
        assert_eq!(
            TileArrangement::for_height(68.0),
            TileArrangement::SideBySide
        );
        assert_eq!(TileArrangement::for_height(68.5), TileArrangement::Stacked);
        assert_eq!(TileArrangement::for_height(120.0), TileArrangement::Stacked);
    }

    #[test]
    fn column_tiles_share_the_height() {
        assert_eq!(column_tile_height(248.0, 4, TILE_GAP), 59.0);
        assert_eq!(column_tile_height(100.0, 0, TILE_GAP), 100.0);
    }

    #[test]
    fn frame_padding_and_border_add_up_to_the_chrome() {
        let padding = frame_padding();
        assert_eq!(
            padding.left + padding.right + 2.0 * FRAME_BORDER,
            CHROME_WIDTH
        );
        assert_eq!(
            padding.top + padding.bottom + 2.0 * FRAME_BORDER,
            CHROME_HEIGHT
        );
    }

    #[test]
    fn sizes_are_floored_at_the_absolute_minimum() {
        assert_eq!(floored(Size::new(24.0, 10.0)), Size::new(80.0, 40.0));
        assert_eq!(floored(Size::new(940.0, 48.0)), Size::new(940.0, 48.0));
    }
}
