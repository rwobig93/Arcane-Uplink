//! Canvas chart family: time-series charts plus the shared pieces gauges, bars, sparklines and
//! the heat grid build on.
//!
//! A feature owns a [`ChartState`], feeds it with [`ChartState::set_data`] and
//! [`ChartState::set_window`] from `update`, and renders it with [`ChartState::view`]. New data
//! eases from what is on screen to the new values (y-values and auto-scaled bounds), the x
//! window moves without easing, and reduced motion snaps. The state implements
//! [`Animate`](crate::motion::Animate), so the app's frame subscription only runs while a chart
//! is still moving; settled charts redraw from their [`KeyedCache`]s.

mod cache;
mod data;
mod decimate;
mod easing;
mod hover;
mod program;
mod style;
mod sync;
mod ticks;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use iced::widget::{container, row, text, Row};
use iced::{Alignment, Element};
use uplink_proto::query::{TimeRange, UnixMs};

pub use cache::KeyedCache;
pub use data::{ChartData, ChartKind, Series, YAxis};
pub use decimate::{point_count_from_pixel_width, Decimator, PointCountOptions, Sample};
pub use easing::{is_moving, EasedPoints};
pub use hover::{in_window, nearest_index, tooltip_origin};
pub use program::Chart;
pub use style::{AnimatedTone, ChartColors, RoleColors, Tone};
pub use sync::{ChartId, HoverSync};
pub use ticks::{NiceScale, TimeAxis, TimeTick};

pub(crate) use style::mix;

use self::easing::EasedSeries;
use self::program::{GridKey, SeriesKey};
use crate::kit::focus_button::focus_button;
use crate::motion::{Animate, Animated, Easing, MotionClock, MotionDuration};
use crate::theme::{ButtonKind, Palette};

/// Default motion for chart-family values: quick, front-loaded settle.
pub const CHART_DURATION: MotionDuration = MotionDuration::Slow;
pub const CHART_EASING: Easing = Easing::EaseOutCubic;

/// Formats a series value for axis labels and tooltips.
#[derive(Clone)]
pub struct ValueFormat(Arc<dyn Fn(f32) -> String + Send + Sync>);

impl ValueFormat {
    pub fn new(format: impl Fn(f32) -> String + Send + Sync + 'static) -> Self {
        Self(Arc::new(format))
    }

    /// Non-finite values render as `-`, so a formatter only ever sees real numbers.
    pub fn format(&self, value: f32) -> String {
        if value.is_finite() {
            (self.0)(value)
        } else {
            "-".to_owned()
        }
    }
}

impl Default for ValueFormat {
    /// Integers bare, anything else to two decimals.
    fn default() -> Self {
        Self::new(|v| {
            if v.fract() == 0.0 {
                format!("{v}")
            } else {
                format!("{v:.2}")
            }
        })
    }
}

impl fmt::Debug for ValueFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ValueFormat")
    }
}

/// Row order of the hover tooltip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TooltipOrder {
    /// Series order.
    #[default]
    Series,
    /// Highest hovered value first, series without a value last.
    ValueDesc,
}

/// Owned, eased state of one chart.
#[derive(Debug)]
pub struct ChartState {
    kind: ChartKind,
    y_axis: YAxis,
    data: ChartData,
    eased: Vec<EasedSeries>,
    hidden: BTreeSet<String>,
    window: Option<TimeRange>,
    y_lo: Animated,
    y_hi: Animated,
    y_ready: bool,
    duration: Duration,
    easing: Easing,
    revision: u64,
    time_axis: Option<TimeAxis>,
    value_format: ValueFormat,
    tooltip_order: TooltipOrder,
    tooltip_total: Option<String>,
    guide: Option<UnixMs>,
    grid_cache: KeyedCache<GridKey>,
    series_cache: KeyedCache<SeriesKey>,
}

impl ChartState {
    pub fn new(kind: ChartKind) -> Self {
        let duration = CHART_DURATION.as_duration();
        Self {
            kind,
            y_axis: YAxis::default(),
            data: ChartData::default(),
            eased: Vec::new(),
            hidden: BTreeSet::new(),
            window: None,
            y_lo: Animated::new(0.0, duration, CHART_EASING),
            y_hi: Animated::new(1.0, duration, CHART_EASING),
            y_ready: false,
            duration,
            easing: CHART_EASING,
            revision: 0,
            time_axis: None,
            value_format: ValueFormat::default(),
            tooltip_order: TooltipOrder::default(),
            tooltip_total: None,
            guide: None,
            grid_cache: KeyedCache::default(),
            series_cache: KeyedCache::default(),
        }
    }

    pub fn with_y_axis(mut self, y_axis: YAxis) -> Self {
        self.y_axis = y_axis;
        if let YAxis::Fixed { min, max } = y_axis {
            let now = std::time::Instant::now();
            self.y_lo.snap(min, now);
            self.y_hi.snap(max, now);
            self.y_ready = true;
        }
        self
    }

    /// Overrides the easing used for values and bounds set after this call.
    pub fn with_motion(mut self, duration: impl Into<Duration>, easing: Easing) -> Self {
        self.duration = duration.into();
        self.easing = easing;
        self.y_lo = Animated::new(self.y_lo.target(), self.duration, easing);
        self.y_hi = Animated::new(self.y_hi.target(), self.duration, easing);
        self
    }

    pub fn with_value_format(mut self, format: ValueFormat) -> Self {
        self.value_format = format;
        self
    }

    pub fn with_tooltip_order(mut self, order: TooltipOrder) -> Self {
        self.tooltip_order = order;
        self
    }

    /// Adds a final `label  value` tooltip line with the sum of the visible series at the
    /// hovered sample.
    pub fn with_tooltip_total(mut self, label: impl Into<String>) -> Self {
        self.tooltip_total = Some(label.into());
        self
    }

    /// Time zone used for axis and tooltip labels; the machine local offset by default.
    pub fn with_time_axis(mut self, axis: TimeAxis) -> Self {
        self.time_axis = Some(axis);
        self
    }

    /// Hover time of a linked chart (see [`HoverSync`]). Drawn as a crosshair and tooltip while
    /// this chart has no hover of its own; only the overlay layer reads it, so the grid and
    /// series caches stay valid.
    pub fn set_guide(&mut self, guide: Option<UnixMs>) {
        self.guide = guide;
    }

    pub fn guide(&self) -> Option<UnixMs> {
        self.guide
    }

    pub fn kind(&self) -> ChartKind {
        self.kind
    }

    pub fn data(&self) -> &ChartData {
        &self.data
    }

    /// The x window shown: the one set explicitly, otherwise the data extent.
    pub fn window(&self) -> Option<TimeRange> {
        self.window.or_else(|| self.data.extent())
    }

    pub fn value_format(&self) -> &ValueFormat {
        &self.value_format
    }

    pub fn time_axis(&self) -> TimeAxis {
        self.time_axis.unwrap_or_default()
    }

    /// Replaces the data. Series are matched to their previous values by label; every point
    /// eases from the curve currently on screen.
    pub fn set_data(&mut self, data: ChartData, clock: &MotionClock) {
        let data = data.normalized();
        if data == self.data {
            return;
        }
        let mut previous = std::mem::take(&mut self.eased);
        self.eased = data
            .series
            .iter()
            .map(|series| {
                let mut eased = previous
                    .iter()
                    .position(|old| old.label == series.label)
                    .map(|i| previous.swap_remove(i))
                    .unwrap_or_else(|| {
                        EasedSeries::new(series.label.clone(), self.duration, self.easing)
                    });
                eased.retarget(&self.data.xs, &data.xs, &series.values, clock);
                eased
            })
            .collect();
        self.data = data;
        self.retarget_y(clock);
        self.revision += 1;
    }

    /// Moves the x window (`None` follows the data extent). The window itself never eases;
    /// auto-scaled y bounds do.
    pub fn set_window(&mut self, window: Option<TimeRange>, clock: &MotionClock) {
        if window == self.window {
            return;
        }
        self.window = window;
        self.retarget_y(clock);
        self.revision += 1;
    }

    pub fn is_hidden(&self, index: usize) -> bool {
        self.data
            .series
            .get(index)
            .is_some_and(|s| self.hidden.contains(&s.label))
    }

    /// Shows or hides a series; hidden series leave the auto scale and the tooltip.
    pub fn toggle_series(&mut self, index: usize, clock: &MotionClock) {
        let Some(label) = self.data.series.get(index).map(|s| s.label.clone()) else {
            return;
        };
        if !self.hidden.remove(&label) {
            self.hidden.insert(label);
        }
        self.retarget_y(clock);
        self.revision += 1;
    }

    /// Hides or shows every series at once.
    pub fn set_all_hidden(&mut self, hidden: bool, clock: &MotionClock) {
        self.hidden = if hidden {
            self.data.series.iter().map(|s| s.label.clone()).collect()
        } else {
            BTreeSet::new()
        };
        self.retarget_y(clock);
        self.revision += 1;
    }

    pub fn y_bounds(&self, clock: &MotionClock) -> (f32, f32) {
        let lo = self.y_lo.value(clock);
        let hi = self.y_hi.value(clock);
        if hi - lo > f32::EPSILON {
            (lo, hi)
        } else {
            (lo, lo + 1.0)
        }
    }

    /// Bounds the y scale is easing towards.
    pub fn y_target(&self) -> (f32, f32) {
        let (lo, hi) = (self.y_lo.target(), self.y_hi.target());
        if hi - lo > f32::EPSILON {
            (lo, hi)
        } else {
            (lo, lo + 1.0)
        }
    }

    pub fn view<'a, M: 'a>(&'a self, clock: &MotionClock, palette: &Palette) -> Chart<'a, M> {
        Chart::new(self, *clock, ChartColors::from_palette(palette))
    }

    /// Clickable legend; dimmed entries are hidden series.
    pub fn legend<'a, M: Clone + 'a>(
        &'a self,
        palette: Palette,
        on_toggle: impl Fn(usize) -> M + 'a,
    ) -> Element<'a, M> {
        Row::with_children(self.legend_entries(palette, on_toggle))
            .spacing(6)
            .wrap()
            .into()
    }

    fn legend_entries<'a, M: Clone + 'a>(
        &'a self,
        palette: Palette,
        on_toggle: impl Fn(usize) -> M + 'a,
    ) -> impl Iterator<Item = Element<'a, M>> {
        let colors = ChartColors::from_palette(&palette);
        self.data.series.iter().enumerate().map(move |(i, series)| {
            let hidden = self.is_hidden(i);
            let color = colors.resolve(series, i);
            let alpha = if hidden { 0.3 } else { 1.0 };
            let swatch = container(iced::widget::space().width(10).height(10))
                .style(palette.fill(crate::theme::color::with_alpha(color, color.a * alpha), 2.0));
            let label = text(series.label.as_str()).size(12).color(if hidden {
                palette.text_muted
            } else {
                palette.text_secondary
            });
            focus_button(
                palette,
                row![swatch, label].spacing(6).align_y(Alignment::Center),
            )
            .padding([2, 8])
            .style(palette.button(ButtonKind::Ghost))
            .on_press(on_toggle(i))
            .into()
        })
    }

    /// [`Self::legend`] preceded by All and None buttons that show or hide every series.
    pub fn legend_with_bulk<'a, M: Clone + 'a>(
        &'a self,
        palette: Palette,
        on_toggle: impl Fn(usize) -> M + 'a,
        on_all: M,
        on_none: M,
    ) -> Element<'a, M> {
        let bulk = |label: &'static str, message: M| {
            focus_button(palette, text(label).size(12).color(palette.text_secondary))
                .padding([2, 8])
                .style(palette.button(ButtonKind::Ghost))
                .on_press(message)
                .into()
        };
        let entries = [bulk("All", on_all), bulk("None", on_none)]
            .into_iter()
            .chain(self.legend_entries(palette, on_toggle));
        Row::with_children(entries).spacing(6).wrap().into()
    }

    /// Sum of the visible series at sample `index`; gaps count as nothing.
    fn total_at(&self, index: usize) -> f32 {
        self.visible_series()
            .filter_map(|(_, s)| s.values.get(index).copied().flatten())
            .sum()
    }

    fn visible_series(&self) -> impl Iterator<Item = (usize, &Series)> {
        self.data
            .series
            .iter()
            .enumerate()
            .filter(|(_, s)| !self.hidden.contains(&s.label))
    }

    fn data_bounds(&self) -> Option<(f32, f32)> {
        let window = self.window()?;
        let span = hover::in_window(&self.data.xs, window);
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        if self.kind == ChartKind::StackedBar {
            for i in span {
                let total: f32 = self
                    .visible_series()
                    .filter_map(|(_, s)| s.values[i])
                    .filter(|v| *v > 0.0)
                    .sum();
                hi = hi.max(total);
            }
            lo = 0.0;
        } else {
            for (_, series) in self.visible_series() {
                for v in series.values[span.clone()].iter().flatten() {
                    lo = lo.min(*v);
                    hi = hi.max(*v);
                }
            }
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    fn retarget_y(&mut self, clock: &MotionClock) {
        let (lo, hi) = match self.y_axis {
            YAxis::Fixed { min, max } => (min, max),
            YAxis::Auto | YAxis::AutoFromZero => {
                let Some((mut lo, mut hi)) = self.data_bounds() else {
                    return;
                };
                if self.y_axis == YAxis::AutoFromZero || self.kind == ChartKind::StackedBar {
                    lo = lo.min(0.0);
                    hi = hi.max(0.0);
                }
                let nice = NiceScale::new(lo, hi, 5);
                (nice.min, nice.max)
            }
        };
        if self.y_ready {
            self.y_lo.set(lo, clock);
            self.y_hi.set(hi, clock);
        } else {
            self.y_lo.snap(lo, clock.now());
            self.y_hi.snap(hi, clock.now());
            self.y_ready = true;
        }
    }
}

impl Animate for ChartState {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        is_moving(&self.y_lo, clock)
            || is_moving(&self.y_hi, clock)
            || self.eased.iter().any(|s| s.is_animating(clock))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn line(values: &[f32]) -> ChartData {
        let xs = (0..values.len() as i64).map(|i| i * 1_000).collect();
        ChartData::new(xs).with_series(Series::new(
            "cpu",
            values.iter().copied().map(Some).collect(),
        ))
    }

    #[test]
    fn new_data_eases_then_settles() {
        let t0 = Instant::now();
        let c0 = MotionClock::new(t0, false);
        let mut chart = ChartState::new(ChartKind::Line);
        chart.set_data(line(&[10.0, 10.0]), &c0);
        assert!(!chart.is_animating(&c0), "first data snaps");
        chart.set_data(line(&[10.0, 90.0]), &c0);
        let mid = MotionClock::new(t0 + Duration::from_millis(100), false);
        assert!(chart.is_animating(&mid));
        let shown = chart.eased[0].current_at(1, &mid).unwrap();
        assert!(shown > 10.0 && shown < 90.0);
        let end = MotionClock::new(t0 + CHART_DURATION.as_duration(), false);
        assert_eq!(chart.eased[0].current_at(1, &end), Some(90.0));
        assert!(!chart.is_animating(&end));
    }

    #[test]
    fn reduced_motion_snaps_values_and_bounds() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut chart = ChartState::new(ChartKind::Area);
        chart.set_data(line(&[1.0, 2.0]), &clock);
        chart.set_data(line(&[50.0, 400.0]), &clock);
        assert!(!chart.is_animating(&clock));
        assert_eq!(chart.eased[0].current_at(1, &clock), Some(400.0));
        assert_eq!(chart.y_bounds(&clock).1, 400.0);
    }

    #[test]
    fn hidden_series_leave_auto_scale() {
        let clock = MotionClock::new(Instant::now(), true);
        let data = ChartData::new(vec![0, 1])
            .with_series(Series::new("small", vec![Some(1.0), Some(2.0)]))
            .with_series(Series::new("big", vec![Some(500.0), Some(900.0)]));
        let mut chart = ChartState::new(ChartKind::Line).with_y_axis(YAxis::AutoFromZero);
        chart.set_data(data, &clock);
        assert_eq!(chart.y_bounds(&clock), (0.0, 1000.0));
        chart.toggle_series(1, &clock);
        assert!(chart.is_hidden(1));
        assert_eq!(chart.y_bounds(&clock), (0.0, 2.0));
    }

    #[test]
    fn all_and_none_set_every_series_hidden_state() {
        let clock = MotionClock::new(Instant::now(), true);
        let data = ChartData::new(vec![0, 1])
            .with_series(Series::new("small", vec![Some(1.0), Some(2.0)]))
            .with_series(Series::new("big", vec![Some(500.0), Some(900.0)]));
        let mut chart = ChartState::new(ChartKind::Line);
        chart.set_data(data, &clock);
        chart.toggle_series(0, &clock);
        chart.set_all_hidden(true, &clock);
        assert!(chart.is_hidden(0) && chart.is_hidden(1));
        chart.set_all_hidden(false, &clock);
        assert!(!chart.is_hidden(0) && !chart.is_hidden(1));
    }

    #[test]
    fn stacked_bars_scale_to_totals_from_zero() {
        let clock = MotionClock::new(Instant::now(), true);
        let data = ChartData::new(vec![0, 1])
            .with_series(Series::new("a", vec![Some(30.0), Some(10.0)]))
            .with_series(Series::new("b", vec![Some(40.0), None]));
        let mut chart = ChartState::new(ChartKind::StackedBar);
        chart.set_data(data, &clock);
        assert_eq!(chart.y_bounds(&clock), (0.0, 80.0));
    }

    #[test]
    fn identical_data_does_not_restart_motion() {
        let t0 = Instant::now();
        let mut chart = ChartState::new(ChartKind::Line);
        chart.set_data(line(&[1.0]), &MotionClock::new(t0, false));
        chart.set_data(line(&[5.0]), &MotionClock::new(t0, false));
        let rev = chart.revision;
        let late = MotionClock::new(t0 + Duration::from_secs(1), false);
        chart.set_data(line(&[5.0]), &late);
        assert_eq!(chart.revision, rev);
        assert!(!chart.is_animating(&late));
    }

    #[test]
    fn default_value_format() {
        let f = ValueFormat::default();
        assert_eq!(f.format(3.0), "3");
        assert_eq!(f.format(2.345), "2.35");
        assert_eq!(f.format(f32::NAN), "-");
    }

    #[test]
    fn tooltip_total_sums_visible_series_only() {
        let clock = MotionClock::new(Instant::now(), true);
        let data = ChartData::new(vec![0, 1])
            .with_series(Series::new("a", vec![Some(30.0), Some(10.0)]))
            .with_series(Series::new("b", vec![Some(40.0), None]))
            .with_series(Series::new("hidden", vec![Some(500.0), Some(500.0)]));
        let mut chart = ChartState::new(ChartKind::StackedBar).with_tooltip_total("Total");
        chart.set_data(data, &clock);
        chart.toggle_series(2, &clock);
        assert_eq!(chart.total_at(0), 70.0);
        assert_eq!(chart.total_at(1), 10.0);
    }

    #[test]
    fn setting_a_guide_leaves_the_cache_inputs_alone() {
        let clock = MotionClock::new(Instant::now(), true);
        let mut chart = ChartState::new(ChartKind::Line);
        chart.set_data(line(&[1.0, 2.0]), &clock);
        let (revision, bounds, window) = (chart.revision, chart.y_target(), chart.window());
        chart.set_guide(Some(500));
        assert_eq!(chart.guide(), Some(500));
        assert_eq!(
            (chart.revision, chart.y_target(), chart.window()),
            (revision, bounds, window)
        );
        assert!(!chart.is_animating(&clock));
    }
}
