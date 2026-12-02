//! One metric's history chart: its request bookkeeping, scaled data and display state.

use uplink_proto::query::{SeriesPoint, TimeRange};
use uplink_proto::resources::{ResourceMetric, SeriesDescriptor, SeriesHistory, SeriesKey};

use super::groups::is_network_rate_metric;
use crate::config::NetworkRateUnit;
use crate::features::resources::live::client::Failure;
use crate::features::resources::live::labels::series_label;
use crate::format::units::{format_resource_history_value, metric_panel_title, scale_metric_unit};
use crate::kit::chart::{ChartData, ChartKind, ChartState, Series, ValueFormat, YAxis};
use crate::motion::{Animate, MotionClock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Loading,
    Ready,
    Unavailable(String),
    Failed,
}

#[derive(Debug)]
pub struct MetricChart {
    key: SeriesKey,
    title: String,
    unit: Option<String>,
    chart: ChartState,
    points: Vec<SeriesPoint>,
    status: Status,
    /// Generation of the request this chart last sent.
    requested: Option<u64>,
    display_unit: Option<String>,
}

impl MetricChart {
    pub fn new(descriptor: &SeriesDescriptor) -> Self {
        let key = descriptor.key.clone();
        let y_axis = match key.metric {
            ResourceMetric::TemperatureCelsius | ResourceMetric::CpuFrequencyMhz => YAxis::Auto,
            _ => YAxis::AutoFromZero,
        };
        let unit = Some(descriptor.unit.clone()).filter(|u| !u.is_empty());
        Self {
            title: series_label(&key),
            display_unit: unit.clone(),
            chart: ChartState::new(ChartKind::Line)
                .with_y_axis(y_axis)
                .with_value_format(ValueFormat::new(|v| {
                    format_resource_history_value(f64::from(v))
                })),
            key,
            unit,
            points: Vec::new(),
            status: Status::Loading,
            requested: None,
        }
    }

    pub fn key(&self) -> &SeriesKey {
        &self.key
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn chart(&self) -> &ChartState {
        &self.chart
    }

    pub fn chart_mut(&mut self) -> &mut ChartState {
        &mut self.chart
    }

    /// Panel title: the label plus the unit the plotted numbers are in.
    pub fn panel_title(&self) -> String {
        metric_panel_title(&self.title, self.display_unit.as_deref())
    }

    pub fn has_points(&self) -> bool {
        !self.points.is_empty()
    }

    pub fn needs_load(&self, generation: u64) -> bool {
        self.requested != Some(generation)
    }

    /// Marks a request as sent. Data already on screen stays until the reply replaces it.
    pub fn begin_load(&mut self, generation: u64) {
        self.requested = Some(generation);
        if self.points.is_empty() {
            self.status = Status::Loading;
        }
    }

    /// Stores a reply unless a newer request has superseded it.
    pub fn apply(
        &mut self,
        generation: u64,
        result: Result<SeriesHistory, Failure>,
        window: TimeRange,
        rate: NetworkRateUnit,
        clock: &MotionClock,
    ) {
        if self.requested != Some(generation) {
            return;
        }
        match result {
            Ok(history) => {
                self.points = history.points;
                self.status = Status::Ready;
                self.rebuild(window, rate, clock);
            }
            Err(failure) if failure.is_unavailable() => {
                self.status = Status::Unavailable(failure.message());
            }
            Err(_) => self.status = Status::Failed,
        }
    }

    /// Re-renders the stored points, for a new window or network rate unit.
    pub fn rebuild(&mut self, window: TimeRange, rate: NetworkRateUnit, clock: &MotionClock) {
        let raw: Vec<f64> = self.points.iter().map(|p| p.value).collect();
        let scaled = scale_metric_unit(
            self.unit.as_deref(),
            &raw,
            is_network_rate_metric(self.key.metric).then_some(rate),
        );
        self.display_unit = scaled.unit;
        let xs = self.points.iter().map(|p| p.ts_unix_ms).collect();
        let values = scaled.values.iter().map(|v| Some(*v as f32)).collect();
        self.chart.set_data(
            ChartData::new(xs).with_series(Series::new(self.title.clone(), values)),
            clock,
        );
        self.chart.set_window(Some(window), clock);
    }
}

impl Animate for MetricChart {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.chart.is_animating(clock)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn clock() -> MotionClock {
        MotionClock::new(Instant::now(), true)
    }

    fn descriptor(metric: ResourceMetric, unit: &str) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, None),
            unit: unit.into(),
        }
    }

    fn history(metric: ResourceMetric, values: &[f64]) -> SeriesHistory {
        SeriesHistory {
            key: SeriesKey::new(metric, None),
            points: values
                .iter()
                .enumerate()
                .map(|(i, v)| SeriesPoint {
                    ts_unix_ms: i as i64 * 1000,
                    value: *v,
                })
                .collect(),
        }
    }

    const WINDOW: TimeRange = TimeRange {
        start_unix_ms: 0,
        end_unix_ms: 10_000,
    };

    #[test]
    fn memory_is_plotted_in_binary_units() {
        let mut chart = MetricChart::new(&descriptor(ResourceMetric::MemoryUsedBytes, "bytes"));
        chart.begin_load(1);
        chart.apply(
            1,
            Ok(history(
                ResourceMetric::MemoryUsedBytes,
                &[1_048_576.0, 2_097_152.0],
            )),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(chart.panel_title(), "Memory used (MiB)");
        assert_eq!(
            chart.chart().data().series[0].values,
            vec![Some(1.0), Some(2.0)]
        );
    }

    #[test]
    fn disk_throughput_ignores_the_network_rate_unit() {
        let mut chart = MetricChart::new(&descriptor(ResourceMetric::DiskReadBps, "bytes/s"));
        chart.begin_load(1);
        chart.apply(
            1,
            Ok(history(ResourceMetric::DiskReadBps, &[1_048_576.0])),
            WINDOW,
            NetworkRateUnit::Bits,
            &clock(),
        );
        assert_eq!(chart.panel_title(), "Disk read (MiB/s)");
    }

    #[test]
    fn network_rates_follow_the_rate_unit() {
        let mut chart = MetricChart::new(&descriptor(ResourceMetric::NetRxBps, "bytes/s"));
        chart.begin_load(1);
        chart.apply(
            1,
            Ok(history(ResourceMetric::NetRxBps, &[125_000.0])),
            WINDOW,
            NetworkRateUnit::Bits,
            &clock(),
        );
        assert_eq!(chart.panel_title(), "Network in (Mbps)");
        assert_eq!(chart.chart().data().series[0].values, vec![Some(1.0)]);
    }

    #[test]
    fn replies_to_superseded_requests_are_dropped() {
        let mut chart = MetricChart::new(&descriptor(ResourceMetric::CpuTotalPct, "%"));
        chart.begin_load(2);
        chart.apply(
            1,
            Ok(history(ResourceMetric::CpuTotalPct, &[5.0])),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(chart.status(), &Status::Loading);
        assert!(!chart.has_points());
    }

    #[test]
    fn failures_keep_their_reason_only_when_unavailable() {
        let mut chart = MetricChart::new(&descriptor(ResourceMetric::CpuTotalPct, "%"));
        chart.begin_load(1);
        chart.apply(
            1,
            Err(Failure::NotConnected),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(
            chart.status(),
            &Status::Unavailable(Failure::NotConnected.message())
        );
        chart.begin_load(2);
        chart.apply(
            2,
            Err(Failure::Failed("boom".into())),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(chart.status(), &Status::Failed);
    }

    #[test]
    fn non_finite_samples_become_gaps_not_zeros() {
        let mut chart = MetricChart::new(&descriptor(ResourceMetric::CpuTotalPct, "%"));
        chart.begin_load(1);
        chart.apply(
            1,
            Ok(history(ResourceMetric::CpuTotalPct, &[1.0, f64::NAN, 3.0])),
            WINDOW,
            NetworkRateUnit::default(),
            &clock(),
        );
        assert_eq!(
            chart.chart().data().series[0].values,
            vec![Some(1.0), None, Some(3.0)]
        );
    }
}
