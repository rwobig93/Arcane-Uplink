use iced::Color;

use super::style::Tone;
use uplink_proto::query::{TimeRange, UnixMs};

/// How series are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChartKind {
    #[default]
    Line,
    /// Line with a translucent fill down to the plot floor.
    Area,
    /// One bar per x value with the visible series stacked on top of each other.
    StackedBar,
}

/// Vertical scale.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum YAxis {
    Fixed {
        min: f32,
        max: f32,
    },
    /// Nice bounds around the visible data.
    #[default]
    Auto,
    /// Nice bounds that always include zero, for rates and counts.
    AutoFromZero,
}

/// One named series aligned with [`ChartData::xs`]; `None` is a gap, never zero.
#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub label: String,
    /// Falls back to the theme's series rotation when unset.
    pub color: Option<Color>,
    /// Palette role used when no explicit colour is set; resolved at draw time so theme switches recolour it.
    pub tone: Option<Tone>,
    pub values: Vec<Option<f32>>,
    /// Tooltip rows of pinned series come after all others, whatever the tooltip order.
    pub pinned_last: bool,
}

impl Series {
    pub fn new(label: impl Into<String>, values: Vec<Option<f32>>) -> Self {
        Self {
            label: label.into(),
            color: None,
            tone: None,
            values,
            pinned_last: false,
        }
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }

    /// Keeps this series' tooltip row last, e.g. an "Other" remainder.
    pub fn pinned_last(mut self) -> Self {
        self.pinned_last = true;
        self
    }
}

/// Column-aligned chart data: shared ascending timestamps plus one value column per series.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChartData {
    pub xs: Vec<UnixMs>,
    pub series: Vec<Series>,
}

impl ChartData {
    pub fn new(xs: Vec<UnixMs>) -> Self {
        Self {
            xs,
            series: Vec::new(),
        }
    }

    pub fn with_series(mut self, series: Series) -> Self {
        self.series.push(series);
        self
    }

    /// First to last timestamp, widened by 1 ms so the last sample sits inside the
    /// exclusive end.
    pub fn extent(&self) -> Option<TimeRange> {
        let (first, last) = (*self.xs.first()?, *self.xs.last()?);
        Some(TimeRange::new(first, last.max(first) + 1))
    }

    /// Pads or truncates every series to the x length and turns non-finite values into gaps.
    pub(crate) fn normalized(mut self) -> Self {
        let n = self.xs.len();
        for series in &mut self.series {
            series.values.resize(n, None);
            for value in &mut series.values {
                if value.is_some_and(|v| !v.is_finite()) {
                    *value = None;
                }
            }
        }
        self
    }

    /// Index range of samples inside `window`, plus one neighbour on each side so lines
    /// reach the plot edges.
    pub(crate) fn visible_span(&self, window: TimeRange) -> std::ops::Range<usize> {
        let lo = self.xs.partition_point(|&x| x < window.start_unix_ms);
        let hi = self.xs.partition_point(|&x| x < window.end_unix_ms);
        lo.saturating_sub(1)..(hi + 1).min(self.xs.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_lengths_and_non_finite() {
        let data = ChartData::new(vec![1, 2, 3])
            .with_series(Series::new("a", vec![Some(1.0), Some(f32::NAN)]))
            .normalized();
        assert_eq!(data.series[0].values, vec![Some(1.0), None, None]);
    }

    #[test]
    fn visible_span_includes_edge_neighbours() {
        let data = ChartData::new(vec![0, 10, 20, 30, 40]);
        assert_eq!(data.visible_span(TimeRange::new(15, 35)), 1..5);
        assert_eq!(data.visible_span(TimeRange::new(0, 100)), 0..5);
    }
}
