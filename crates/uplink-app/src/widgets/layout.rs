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
/// The frame padding that, with [`FRAME_BORDER`], adds up to the chrome constants.
pub fn frame_padding() -> iced::Padding {
    iced::Padding {
        top: CHROME_HEIGHT / 2.0 - FRAME_BORDER,
        bottom: CHROME_HEIGHT / 2.0 - FRAME_BORDER,
        left: CHROME_WIDTH / 2.0 - FRAME_BORDER,
        right: CHROME_WIDTH / 2.0 - FRAME_BORDER,
    }
}

/// Raises `size` to the absolute floor every widget window keeps.
pub fn floored(size: Size) -> Size {
    let (width, height) = WidgetGeometry::effective_min(None);
    Size::new(size.width.max(width as f32), size.height.max(height as f32))
}

/// Slack for comparing laid-out sizes, so rounding never tips a fitting grid into scrolling.
const FIT_EPSILON: f32 = 0.01;

/// Which arrangement wins when two fit equally well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    /// Prefer more columns.
    Row,
    /// Prefer more rows.
    Column,
}

/// The axis a grid scrolls along when no arrangement fits the space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    None,
    Horizontal,
    Vertical,
}

/// One arrangement of tiles in a grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlowLayout {
    pub columns: usize,
    pub rows: usize,
    /// A cell of a full row. A shorter last row stretches its tiles across the full width, so
    /// no cell is left empty.
    pub tile: Size,
    /// The grid's size: the available space, or more along the [`Overflow`] axis.
    pub content: Size,
    pub overflow: Overflow,
}

impl FlowLayout {
    const EMPTY: Self = Self {
        columns: 0,
        rows: 0,
        tile: Size::ZERO,
        content: Size::ZERO,
        overflow: Overflow::None,
    };
}

/// How tiles of one density reflow into a grid that fills the space they are given.
///
/// Every grid where each tile keeps `min_tile` is a candidate. The winner gives the tile chart
/// (the tile below its `header`) the largest box of `aspect` width over height, so a wide space
/// lays the tiles out as a row, a tall one as a column and a roughly square one as a grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileFlow {
    /// The smallest box a tile stays readable in.
    pub min_tile: Size,
    /// The part of a tile's height its chart does not get.
    pub header: f32,
    /// Chart width over height the arrangement aims for.
    pub aspect: f32,
    pub gap: f32,
    pub orientation: Orientation,
}

impl TileFlow {
    /// Lays out `count` tiles in `available` (the space inside the frame chrome).
    pub fn layout(&self, available: Size, count: usize) -> FlowLayout {
        if count == 0 {
            return FlowLayout::EMPTY;
        }
        let mut best: Option<(f32, FlowLayout)> = None;
        for columns in self.candidate_columns(count) {
            let rows = count.div_ceil(columns);
            let tile = Size::new(
                share(available.width, columns, self.gap),
                share(available.height, rows, self.gap),
            );
            if tile.width + FIT_EPSILON < self.min_tile.width
                || tile.height + FIT_EPSILON < self.min_tile.height
            {
                continue;
            }
            let score = (tile.width / self.aspect).min(tile.height - self.header);
            if best.is_none_or(|(top, _)| score > top + FIT_EPSILON) {
                let layout = FlowLayout {
                    columns,
                    rows,
                    tile,
                    content: available,
                    overflow: Overflow::None,
                };
                best = Some((score, layout));
            }
        }
        match best {
            Some((_, layout)) => layout,
            None => self.overflowing(available, count),
        }
    }

    /// The fewest columns for each row count, in the order ties are settled: a column count
    /// that needs as many rows as a smaller one only makes the tiles narrower.
    fn candidate_columns(&self, count: usize) -> Vec<usize> {
        let mut columns: Vec<usize> = (1..=count)
            .filter(|&c| count.div_ceil(count.div_ceil(c)) == c)
            .collect();
        if self.orientation == Orientation::Row {
            columns.reverse();
        }
        columns
    }

    /// No grid fits: tiles keep their minimum along the window's long axis and scroll that way,
    /// with as many lines across the short axis as fit.
    fn overflowing(&self, available: Size, count: usize) -> FlowLayout {
        let horizontal = available.width >= available.height;
        let (along, across, min_along, min_across) = if horizontal {
            (
                available.width,
                available.height,
                self.min_tile.width,
                self.min_tile.height,
            )
        } else {
            (
                available.height,
                available.width,
                self.min_tile.height,
                self.min_tile.width,
            )
        };
        let lines = fitting(across, min_across, self.gap).clamp(1, count);
        let per_line = count.div_ceil(lines);
        let lines = count.div_ceil(per_line);
        let across_tile = share(across, lines, self.gap);
        let along_tile = share(along, per_line, self.gap).max(min_along);
        let extent = span(along_tile, per_line, self.gap).max(along);
        let overflows = extent > along + FIT_EPSILON;
        if horizontal {
            FlowLayout {
                columns: per_line,
                rows: lines,
                tile: Size::new(along_tile, across_tile),
                content: Size::new(extent, available.height),
                overflow: if overflows {
                    Overflow::Horizontal
                } else {
                    Overflow::None
                },
            }
        } else {
            FlowLayout {
                columns: lines,
                rows: per_line,
                tile: Size::new(across_tile, along_tile),
                content: Size::new(available.width, extent),
                overflow: if overflows {
                    Overflow::Vertical
                } else {
                    Overflow::None
                },
            }
        }
    }

    /// The smallest window: one tile plus the frame chrome, never below the absolute floor.
    pub fn min_window(&self) -> Size {
        floored(Size::new(
            self.min_tile.width + CHROME_WIDTH,
            self.min_tile.height + CHROME_HEIGHT,
        ))
    }

    /// The narrowest window `window_height` tall that shows `count` tiles without scrolling.
    pub fn fit_width(&self, count: usize, window_height: f32) -> f32 {
        let minimum = self.min_window().width;
        if count == 0 {
            return minimum;
        }
        let rows = fitting(
            window_height - CHROME_HEIGHT,
            self.min_tile.height,
            self.gap,
        )
        .clamp(1, count);
        let columns = count.div_ceil(rows);
        (span(self.min_tile.width, columns, self.gap) + CHROME_WIDTH).max(minimum)
    }
}

/// Each of `count` equal cells sharing `available` with `gap` between them.
fn share(available: f32, count: usize, gap: f32) -> f32 {
    ((available - count.saturating_sub(1) as f32 * gap) / count as f32).max(0.0)
}

/// Length of `count` cells of `cell` with `gap` between them.
fn span(cell: f32, count: usize, gap: f32) -> f32 {
    count as f32 * cell + count.saturating_sub(1) as f32 * gap
}

/// How many cells of at least `cell` fit in `available`.
fn fitting(available: f32, cell: f32, gap: f32) -> usize {
    ((available + gap + FIT_EPSILON) / (cell + gap))
        .floor()
        .max(0.0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: TileFlow = TileFlow {
        min_tile: Size::new(80.0, 36.0),
        header: 20.0,
        aspect: 2.0,
        gap: TILE_GAP,
        orientation: Orientation::Row,
    };

    fn shape(layout: FlowLayout) -> (usize, usize) {
        (layout.rows, layout.columns)
    }

    fn assert_fills(layout: FlowLayout, available: Size) {
        let width = span(layout.tile.width, layout.columns, TILE_GAP);
        let height = span(layout.tile.height, layout.rows, TILE_GAP);
        assert!((width - available.width).abs() < 1e-3, "{layout:?}");
        assert!((height - available.height).abs() < 1e-3, "{layout:?}");
    }

    #[test]
    fn a_wide_space_lays_four_tiles_out_as_a_row() {
        let space = Size::new(1000.0, 100.0);
        let layout = FLOW.layout(space, 4);
        assert_eq!(shape(layout), (1, 4));
        assert_eq!(layout.overflow, Overflow::None);
        assert_fills(layout, space);
    }

    #[test]
    fn a_tall_space_lays_four_tiles_out_as_a_column() {
        let space = Size::new(300.0, 600.0);
        let layout = FLOW.layout(space, 4);
        assert_eq!(shape(layout), (4, 1));
        assert_eq!(layout.overflow, Overflow::None);
        assert_fills(layout, space);
    }

    #[test]
    fn a_square_space_lays_four_tiles_out_as_a_grid() {
        for side in [300.0, 400.0, 600.0] {
            let space = Size::new(side, side);
            let layout = FLOW.layout(space, 4);
            assert_eq!(shape(layout), (2, 2), "{side}");
            assert_eq!(layout.overflow, Overflow::None);
            assert_fills(layout, space);
        }
    }

    #[test]
    fn the_same_space_reflows_as_the_tile_count_changes() {
        let space = Size::new(400.0, 200.0);
        assert_eq!(shape(FLOW.layout(space, 1)), (1, 1));
        assert_eq!(shape(FLOW.layout(space, 2)), (1, 2));
        assert_eq!(shape(FLOW.layout(space, 4)), (2, 2));
        assert_eq!(shape(FLOW.layout(space, 6)), (2, 3));
        let crowded = FLOW.layout(space, 12);
        assert_eq!(crowded.overflow, Overflow::None);
        assert!(crowded.tile.width >= 80.0 && crowded.tile.height >= 36.0);
        assert_eq!(crowded.rows * crowded.columns, 12);
    }

    #[test]
    fn a_short_last_row_never_adds_an_empty_cell() {
        let layout = FLOW.layout(Size::new(400.0, 300.0), 5);
        assert!(layout.rows * layout.columns >= 5);
        assert!((layout.rows - 1) * layout.columns < 5, "{layout:?}");
    }

    #[test]
    fn the_default_full_strip_stays_one_row_until_two_rows_chart_better() {
        let flat = Size::new(940.0 - CHROME_WIDTH, 48.0 - CHROME_HEIGHT);
        assert_eq!(shape(FLOW.layout(flat, 10)), (1, 10));
        let taller = Size::new(940.0 - CHROME_WIDTH, 200.0);
        assert_eq!(shape(FLOW.layout(taller, 10)), (2, 5));
    }

    #[test]
    fn ties_follow_the_orientation() {
        // Side by side and stacked, both charts get a 120 x 60 box here.
        let space = Size::new(244.0, 164.0);
        let column = TileFlow {
            orientation: Orientation::Column,
            ..FLOW
        };
        assert_eq!(shape(FLOW.layout(space, 2)), (1, 2));
        assert_eq!(shape(column.layout(space, 2)), (2, 1));
    }

    #[test]
    fn a_short_wide_space_that_fits_no_grid_scrolls_sideways() {
        let space = Size::new(600.0, 36.0);
        let layout = FLOW.layout(space, 10);
        assert_eq!(layout.overflow, Overflow::Horizontal);
        assert_eq!(shape(layout), (1, 10));
        assert_eq!(layout.tile.width, 80.0);
        assert_eq!(layout.content.width, 10.0 * 80.0 + 9.0 * TILE_GAP);
        assert_eq!(layout.content.height, 36.0);
    }

    #[test]
    fn a_narrow_tall_space_that_fits_no_grid_scrolls_down() {
        let space = Size::new(124.0, 200.0);
        let layout = FLOW.layout(space, 8);
        assert_eq!(layout.overflow, Overflow::Vertical);
        assert_eq!(shape(layout), (8, 1));
        assert_eq!(layout.tile, Size::new(124.0, 36.0));
        assert_eq!(layout.content.height, 8.0 * 36.0 + 7.0 * TILE_GAP);
    }

    #[test]
    fn exactly_the_minimum_fits_without_scrolling() {
        let space = Size::new(4.0 * 80.0 + 3.0 * TILE_GAP, 36.0);
        let layout = FLOW.layout(space, 4);
        assert_eq!(layout.overflow, Overflow::None);
        assert_eq!(shape(layout), (1, 4));
    }

    #[test]
    fn an_empty_grid_is_empty() {
        assert_eq!(FLOW.layout(Size::new(500.0, 100.0), 0), FlowLayout::EMPTY);
    }

    #[test]
    fn the_minimum_window_holds_one_tile() {
        assert_eq!(FLOW.min_window(), Size::new(96.0, 48.0));
        let tiny = TileFlow {
            min_tile: Size::new(10.0, 10.0),
            ..FLOW
        };
        assert_eq!(tiny.min_window(), floored(Size::ZERO));
    }

    #[test]
    fn the_fit_width_is_only_as_wide_as_the_reflowed_grid_needs() {
        // One row at 48 px: ten tiles side by side.
        assert_eq!(
            FLOW.fit_width(10, 48.0),
            10.0 * 80.0 + 9.0 * TILE_GAP + CHROME_WIDTH
        );
        // Two rows fit at 88 px, so five columns are enough.
        assert_eq!(
            FLOW.fit_width(10, 88.0),
            5.0 * 80.0 + 4.0 * TILE_GAP + CHROME_WIDTH
        );
        assert_eq!(FLOW.fit_width(0, 48.0), FLOW.min_window().width);
        assert_eq!(FLOW.fit_width(10, 2_000.0), FLOW.min_window().width);
        let fit = Size::new(
            FLOW.fit_width(10, 88.0) - CHROME_WIDTH,
            88.0 - CHROME_HEIGHT,
        );
        assert_eq!(FLOW.layout(fit, 10).overflow, Overflow::None);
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
