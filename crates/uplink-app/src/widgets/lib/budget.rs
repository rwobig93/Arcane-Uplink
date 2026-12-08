//! Widget resource budget, separate from the main UI's budget because widgets are optional.
//!
//! The figures are the marginal cost of one more widget once the shared once-per-second feed
//! is running; the one-time feed start-up is budgeted separately and not charged per widget.
//! There is no cap on the number of widgets.
//!
//! A network map widget adds no feed of its own: it reuses the Network screen's live
//! subscription, which stays open while a map shows even when the screen does not.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetEstimate {
    pub memory_mb: u32,
    pub cpu_pct: u32,
}

pub struct WidgetBudget;

impl WidgetBudget {
    pub const MEMORY_MB_PER_WIDGET: u32 = 80;
    pub const CPU_PCT_OF_ONE_CORE_PER_WIDGET: u32 = 1;
    pub const UPDATE_INTERVAL_MS: u32 = 1_000;

    /// Marginal estimate for `open_widgets` widgets; negative counts read as none.
    pub fn estimate(open_widgets: i64) -> BudgetEstimate {
        let count = u32::try_from(open_widgets.max(0)).unwrap_or(u32::MAX);
        BudgetEstimate {
            memory_mb: count.saturating_mul(Self::MEMORY_MB_PER_WIDGET),
            cpu_pct: count.saturating_mul(Self::CPU_PCT_OF_ONE_CORE_PER_WIDGET),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_the_per_widget_budget_with_the_open_count() {
        assert_eq!(
            WidgetBudget::estimate(0),
            BudgetEstimate {
                memory_mb: 0,
                cpu_pct: 0
            }
        );
        assert_eq!(
            WidgetBudget::estimate(3),
            BudgetEstimate {
                memory_mb: 240,
                cpu_pct: 3
            }
        );
        assert_eq!(
            WidgetBudget::estimate(-1),
            BudgetEstimate {
                memory_mb: 0,
                cpu_pct: 0
            }
        );
    }
}
