//! Waiting tab (Linux pressure stall information): current `some avg10` bars plus a stored history chart per metric.

use iced::widget::{column, row, text, Row};
use iced::{Element, Length, Task};
use uplink_proto::query::UnixMs;
use uplink_proto::resources::{PressureStats, ResourceMetric, SeriesHistory, SeriesKey};

use super::client::{Failure, ResourcesClient};
use crate::format::units::{format_resource_history_value, metric_panel_title};
use crate::kit::bar::BarState;
use crate::kit::chart::{
    ChartData, ChartKind, ChartState, PointCountOptions, Series, Tone, ValueFormat, YAxis,
};
use crate::kit::last_updated::now_ms;
use crate::kit::panel::Panel;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::motion::{Animate, MotionClock};
use crate::theme::Palette;

/// Pixel width history requests are sized for; the chart fills whatever the window gives it.
const CHART_WIDTH_PX: f32 = 900.0;
const CHART_HEIGHT: f32 = 120.0;
const DEFAULT_RANGE: TimeRangePreset = TimeRangePreset::OneHour;

#[derive(Debug, Clone)]
pub enum Message {
    Range(TimeRangePreset),
    Loaded {
        generation: u64,
        index: usize,
        result: Result<SeriesHistory, Failure>,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum History {
    Loading,
    Ready,
    Unavailable(String),
}

#[derive(Debug)]
struct Metric {
    title: &'static str,
    metric: ResourceMetric,
    bar: BarState,
    value: Option<f32>,
    chart: ChartState,
    history: History,
}

impl Metric {
    fn new(title: &'static str, metric: ResourceMetric) -> Self {
        Self {
            title,
            metric,
            bar: BarState::new(0.0, Tone::Accent),
            value: None,
            chart: ChartState::new(ChartKind::Area)
                .with_y_axis(YAxis::AutoFromZero)
                .with_value_format(ValueFormat::new(|v| {
                    format!("{}%", format_resource_history_value(f64::from(v)))
                })),
            history: History::Loading,
        }
    }
}

#[derive(Debug)]
pub struct State {
    range: TimeRangePreset,
    generation: u64,
    gauges: [Metric; 3],
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            range: DEFAULT_RANGE,
            generation: 0,
            gauges: [
                Metric::new("CPU waiting", ResourceMetric::PressureCpuSomeAvg10),
                Metric::new("Memory waiting", ResourceMetric::PressureMemorySomeAvg10),
                Metric::new("Disk waiting", ResourceMetric::PressureIoSomeAvg10),
            ],
        }
    }

    /// Takes the live pressure reading; `None` while unknown.
    pub fn observe(&mut self, pressure: Option<&PressureStats>, clock: &MotionClock) {
        let values = pressure.map(|p| [p.cpu_some_avg10, p.memory_some_avg10, p.io_some_avg10]);
        for (i, gauge) in self.gauges.iter_mut().enumerate() {
            gauge.value = values
                .map(|v| v[i])
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 100.0) as f32);
            gauge
                .bar
                .set(gauge.value.unwrap_or(0.0) / 100.0, Tone::Accent, clock);
        }
    }

    /// (Re)loads the history of every metric for the current range.
    pub fn load(&mut self, client: &ResourcesClient) -> Task<Message> {
        self.generation += 1;
        let generation = self.generation;
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let range = self.range.window_ending_at(now);
        let points = self
            .range
            .point_count(CHART_WIDTH_PX, &PointCountOptions::default());
        let tasks = self.gauges.iter_mut().enumerate().map(|(index, gauge)| {
            gauge.history = History::Loading;
            let series = SeriesKey::new(gauge.metric, None);
            Task::perform(
                client.clone().history(series, range, points),
                move |result| Message::Loaded {
                    generation,
                    index,
                    result,
                },
            )
        });
        Task::batch(tasks)
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &ResourcesClient,
        clock: &MotionClock,
    ) -> Task<Message> {
        match message {
            Message::Range(range) => {
                self.range = range;
                self.load(client)
            }
            Message::Loaded {
                generation,
                index,
                result,
            } => {
                self.apply(generation, index, result, clock);
                Task::none()
            }
        }
    }

    /// Stores a history reply unless a newer load has superseded it.
    fn apply(
        &mut self,
        generation: u64,
        index: usize,
        result: Result<SeriesHistory, Failure>,
        clock: &MotionClock,
    ) {
        if generation != self.generation {
            return;
        }
        let now = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let window = self.range.window_ending_at(now);
        let Some(gauge) = self.gauges.get_mut(index) else {
            return;
        };
        match result {
            Ok(history) => {
                let xs: Vec<UnixMs> = history.points.iter().map(|p| p.ts_unix_ms).collect();
                let values = history
                    .points
                    .iter()
                    .map(|p| Some(p.value as f32).filter(|v| v.is_finite()))
                    .collect();
                let data = ChartData::new(xs).with_series(Series::new(gauge.title, values));
                gauge.chart.set_data(data, clock);
                gauge.chart.set_window(Some(window), clock);
                gauge.history = History::Ready;
            }
            Err(failure) => gauge.history = History::Unavailable(failure.message()),
        }
    }

    pub fn view<'a>(&'a self, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
        let bars = self.gauges.iter().map(|gauge| {
            let reading = gauge
                .value
                .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}%"));
            let body = column![
                row![
                    text(gauge.title).size(12).color(p.text_secondary),
                    iced::widget::space().width(Length::Fill),
                    text(reading).size(18).color(p.text),
                ],
                gauge.bar.view(clock, &p).thickness(8.0),
            ]
            .spacing(8);
            Panel::new(body).width(Length::FillPortion(1)).view(p)
        });
        let picker = RangePicker::new(TimeRangePreset::ALL, Some(self.range), p, Message::Range);
        let charts = self.gauges.iter().map(|gauge| {
            let body: Element<'a, Message> = match &gauge.history {
                History::Ready => Element::from(gauge.chart.view(clock, &p).height(CHART_HEIGHT)),
                History::Loading => text("Loading history...")
                    .size(13)
                    .color(p.text_muted)
                    .into(),
                History::Unavailable(reason) => {
                    text(reason.as_str()).size(13).color(p.text_muted).into()
                }
            };
            Panel::new(body)
                .title(metric_panel_title(gauge.title, Some("%")))
                .width(Length::Fill)
                .view(p)
        });
        column![
            text("Share of time programs waited for this resource")
                .size(12)
                .color(p.text_secondary),
            Row::with_children(bars).spacing(16),
            picker.view(),
            column(charts).spacing(16),
        ]
        .spacing(12)
        .into()
    }
}

impl Animate for State {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.gauges
            .iter()
            .any(|g| g.bar.is_animating(clock) || g.chart.is_animating(clock))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use uplink_proto::query::SeriesPoint;

    use super::*;

    fn clock() -> MotionClock {
        MotionClock::new(Instant::now(), true)
    }

    #[test]
    fn unknown_pressure_leaves_no_reading() {
        let mut state = State::new();
        state.observe(None, &clock());
        assert!(state.gauges.iter().all(|g| g.value.is_none()));
    }

    #[test]
    fn known_pressure_fills_bars_with_the_fraction() {
        let mut state = State::new();
        let c = clock();
        state.observe(
            Some(&PressureStats {
                cpu_some_avg10: 25.0,
                memory_some_avg10: 0.0,
                io_some_avg10: 100.0,
            }),
            &c,
        );
        assert_eq!(state.gauges[0].bar.target(), 0.25);
        assert_eq!(state.gauges[2].bar.target(), 1.0);
        assert_eq!(state.gauges[1].value, Some(0.0));
    }

    #[test]
    fn stale_history_replies_are_ignored() {
        let mut state = State::new();
        let c = clock();
        state.generation = 2;
        let history = SeriesHistory {
            key: SeriesKey::new(ResourceMetric::PressureCpuSomeAvg10, None),
            points: vec![SeriesPoint {
                ts_unix_ms: 1,
                value: 3.0,
            }],
        };
        state.gauges[0].history = History::Loading;
        state.apply(1, 0, Ok(history.clone()), &c);
        assert_eq!(state.gauges[0].history, History::Loading);

        state.apply(2, 0, Ok(history), &c);
        assert_eq!(state.gauges[0].history, History::Ready);
    }

    #[test]
    fn failed_history_shows_the_reason() {
        let mut state = State::new();
        state.generation = 1;
        state.apply(1, 1, Err(Failure::NotConnected), &clock());
        assert_eq!(
            state.gauges[1].history,
            History::Unavailable(Failure::NotConnected.message())
        );
    }
}
