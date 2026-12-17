//! Per-core load: a grid of eased cells, one per logical CPU.

use iced::widget::{container, responsive, scrollable, text};
use iced::{Element, Length, Size};

use crate::kit::heatgrid::HeatGridState;
use crate::motion::{Animate, Easing, FramePace, MotionClock, MotionDuration};
use crate::theme::Palette;
use crate::widgets::lib::feed::FeedState;

/// Two rows of four readable cells; larger grids stretch to the space or scroll.
pub const MIN_SIZE: Size = Size::new(200.0, 72.0);
const CELL_MIN_WIDTH: f32 = 40.0;
/// The shortest cell, used when the grid has to scroll.
const CELL_HEIGHT: f32 = 28.0;
const CELL_MAX_HEIGHT: f32 = 72.0;
/// The kit grid's own cell gap.
const CELL_GAP: f32 = 4.0;

/// Columns that fit `width` at the cell floor.
pub fn columns_for_width(width: f32) -> usize {
    (((width + CELL_GAP) / (CELL_MIN_WIDTH + CELL_GAP)).floor() as usize).max(1)
}

/// Cell height that fills `height` with `rows` rows, kept between the floor and the cap. A grid
/// that cannot fit at the floor keeps the floor and scrolls.
pub fn cell_height_for(height: f32, rows: usize) -> f32 {
    let rows = rows.max(1) as f32;
    let fill = (height + CELL_GAP) / rows - CELL_GAP;
    fill.clamp(CELL_HEIGHT, CELL_MAX_HEIGHT)
}

#[derive(Debug)]
pub struct PerCoreBody {
    grid: HeatGridState,
    loaded: bool,
}

impl Default for PerCoreBody {
    fn default() -> Self {
        Self {
            grid: HeatGridState::with_motion(MotionDuration::WidgetGlide, Easing::Linear),
            loaded: false,
        }
    }
}

impl PerCoreBody {
    pub fn new() -> Self {
        Self::default()
    }

    /// An unknown core reading stays unknown, never a fabricated idle 0%.
    pub fn apply(&mut self, feed: &FeedState, clock: &MotionClock) {
        let Some(snapshot) = feed.snapshot.as_deref() else {
            return;
        };
        let loads: Vec<Option<f32>> = snapshot
            .cpu
            .per_core_pct
            .iter()
            .map(|v| v.is_finite().then_some(*v as f32))
            .collect();
        self.grid.set(&loads, clock);
        self.loaded = true;
    }

    pub fn view<'a, M: 'a>(
        &'a self,
        palette: &Palette,
        clock: &MotionClock,
        pace: Option<FramePace>,
    ) -> Element<'a, M> {
        let p = *palette;
        let clock = *clock;
        if !self.loaded {
            return container(
                text("Loading per-core data...")
                    .size(12)
                    .color(p.text_muted),
            )
            .center(Length::Fill)
            .into();
        }
        responsive(move |space| {
            let columns = columns_for_width(space.width);
            let rows = self.grid.len().div_ceil(columns);
            let grid = self
                .grid
                .view(&clock, &p)
                .columns(columns)
                .cell_height(cell_height_for(space.height, rows))
                .paced(pace);
            scrollable(grid)
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new().width(3).scroller_width(3),
                ))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(p.scrollable())
                .into()
        })
        .into()
    }
}

impl Animate for PerCoreBody {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.grid.is_animating(clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fill_the_width_at_the_cell_floor() {
        assert_eq!(columns_for_width(10.0), 1);
        assert_eq!(columns_for_width(348.0), 8);
        assert_eq!(columns_for_width(347.0), 7);
    }

    #[test]
    fn cells_stretch_to_the_height_then_scroll_at_the_floor() {
        assert_eq!(cell_height_for(300.0, 2), CELL_MAX_HEIGHT);
        assert!((cell_height_for(100.0, 2) - 48.0).abs() < 0.01);
        assert_eq!(cell_height_for(60.0, 8), CELL_HEIGHT);
        assert_eq!(cell_height_for(60.0, 0), 60.0);
    }
}
