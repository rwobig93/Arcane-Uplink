//! Per-core CPU load grid.

use iced::widget::{container, text};
use iced::Element;

use crate::config::keys::RESOURCES_LIVE_CORES_OPEN;
use crate::kit::collapsible::{Collapsible, UiStateToggle};
use crate::kit::heatgrid::HeatGridState;
use crate::motion::MotionClock;
use crate::theme::Palette;

const MAX_COLUMNS: usize = 8;
const CELL_HEIGHT: f32 = 40.0;

/// Loads as the grid shows them: a reading that is not a finite number is unknown, never 0.
pub fn loads(per_core_pct: &[f64]) -> Vec<Option<f32>> {
    per_core_pct
        .iter()
        .map(|v| v.is_finite().then_some(*v as f32))
        .collect()
}

/// Columns that spread `count` cells over evenly filled rows of at most [`MAX_COLUMNS`].
pub fn columns_for(count: usize) -> usize {
    let rows = count.div_ceil(MAX_COLUMNS).max(1);
    count.div_ceil(rows).max(1)
}

pub fn view<'a, M: Clone + 'a>(
    grid: &'a HeatGridState,
    open: bool,
    on_toggle: impl Fn(UiStateToggle) -> M + 'a,
    p: Palette,
    clock: &MotionClock,
) -> Element<'a, M> {
    let body: Element<'a, M> = if grid.is_empty() {
        text("No per-core data available")
            .size(13)
            .color(p.text_muted)
            .into()
    } else {
        container(
            grid.view(clock, &p)
                .columns(columns_for(grid.len()))
                .cell_height(CELL_HEIGHT),
        )
        .padding([4, 12])
        .into()
    };
    Collapsible::new(
        RESOURCES_LIVE_CORES_OPEN,
        open,
        text("Per-core load").size(14).color(p.text),
        body,
    )
    .view(p, on_toggle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_balance_the_rows() {
        assert_eq!(columns_for(0), 1);
        assert_eq!(columns_for(1), 1);
        assert_eq!(columns_for(4), 4);
        assert_eq!(columns_for(8), 8);
        assert_eq!(columns_for(12), 6);
        assert_eq!(columns_for(16), 8);
        assert_eq!(columns_for(20), 7);
        assert_eq!(columns_for(24), 8);
    }

    #[test]
    fn non_finite_cores_are_unknown() {
        assert_eq!(
            loads(&[12.5, f64::NAN, f64::INFINITY]),
            vec![Some(12.5), None, None]
        );
    }
}
