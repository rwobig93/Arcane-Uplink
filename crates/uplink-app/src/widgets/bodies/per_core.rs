//! Per-core load: a grid of eased cells, one per logical CPU.

use iced::widget::{container, responsive, scrollable, text};
use iced::{Element, Length, Size};

use crate::kit::heatgrid::HeatGridState;
use crate::motion::{Animate, Easing, FramePace, MotionClock, MotionDuration};
use crate::theme::Palette;
use crate::widgets::lib::feed::FeedState;

/// Sized for a readable 8-16 core grid; more cores scroll.
pub const MIN_SIZE: Size = Size::new(360.0, 80.0);
const CELL_MIN_WIDTH: f32 = 40.0;
const CELL_HEIGHT: f32 = 28.0;
/// The kit grid's own cell gap.
const CELL_GAP: f32 = 4.0;

/// Columns that fit `width` at the cell floor.
pub fn columns_for_width(width: f32) -> usize {
    (((width + CELL_GAP) / (CELL_MIN_WIDTH + CELL_GAP)).floor() as usize).max(1)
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
            let grid = self
                .grid
                .view(&clock, &p)
                .columns(columns_for_width(space.width))
                .cell_height(CELL_HEIGHT)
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
}
