//! Per-app traffic history: the selected app and range, the query, and the chart it feeds.

use std::collections::BTreeMap;

use iced::Task;
use uplink_proto::network::{AppRef, AppTraffic, TrafficHistory};
use uplink_proto::query::{SeriesPoint, TimeRange};

use super::client::{Failure, NetworkClient};
use super::Message;
use crate::config::NetworkRateUnit;
use crate::format::rate::scale_network_rate_series;
use crate::kit::chart::{
    ChartData, ChartKind, ChartState, PointCountOptions, Series, ValueFormat, YAxis,
};
use crate::kit::range_picker::TimeRangePreset;
use crate::motion::MotionClock;

/// Pixel width the point count is sized for; the chart fills the screen's content column.
const ASSUMED_CHART_WIDTH_PX: f32 = 1000.0;
const MAX_POINTS: u32 = 2000;

/// What the chart can currently show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    Loading,
    Ready,
    /// The agent does not serve history right now.
    Unavailable(String),
    Failed(String),
}

#[derive(Debug)]
pub struct History {
    selected_app: Option<String>,
    loaded_app: Option<String>,
    preset: Option<TimeRangePreset>,
    last_preset: TimeRangePreset,
    chart: ChartState,
    chart_unit: Option<NetworkRateUnit>,
    data: Option<TrafficHistory>,
    status: Status,
    generation: u64,
}

impl Default for History {
    fn default() -> Self {
        Self {
            selected_app: None,
            loaded_app: None,
            preset: Some(TimeRangePreset::OneHour),
            last_preset: TimeRangePreset::OneHour,
            chart: new_chart(NetworkRateUnit::default()),
            chart_unit: None,
            data: None,
            status: Status::Idle,
            generation: 0,
        }
    }
}

fn new_chart(unit: NetworkRateUnit) -> ChartState {
    let label = scale_network_rate_series(unit, &[]).unit;
    ChartState::new(ChartKind::Area)
        .with_y_axis(YAxis::AutoFromZero)
        .with_value_format(ValueFormat::new(move |v| format!("{v:.2} {label}")))
}

impl History {
    pub fn chart(&self) -> &ChartState {
        &self.chart
    }

    pub fn chart_mut(&mut self) -> &mut ChartState {
        &mut self.chart
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The preset shown as active; `None` while a brushed custom window is on screen.
    pub fn preset(&self) -> Option<TimeRangePreset> {
        self.preset
    }

    pub fn unit_label(&self, unit: NetworkRateUnit) -> &'static str {
        scale_network_rate_series(unit, &[]).unit
    }

    pub fn select_app(&mut self, app_identity_id: String) {
        self.selected_app = Some(app_identity_id);
    }

    pub fn select_preset(&mut self, preset: TimeRangePreset) {
        self.preset = Some(preset);
        self.last_preset = preset;
    }

    /// The chosen app when it is still listed, otherwise the first listed one.
    pub fn effective_app<'a>(&self, apps: &'a [AppTraffic]) -> Option<&'a AppRef> {
        self.selected_app
            .as_deref()
            .and_then(|id| apps.iter().find(|a| a.app.app_identity_id == id))
            .or_else(|| apps.first())
            .map(|a| &a.app)
    }

    /// Whether the chart shows (or is loading) something other than `app_identity_id`.
    pub fn needs_load_for(&self, app_identity_id: &str) -> bool {
        self.loaded_app.as_deref() != Some(app_identity_id)
    }

    pub fn clear(&mut self) {
        self.loaded_app = None;
        self.status = Status::Idle;
    }

    /// Queries the history of `app_identity_id` over the active range.
    pub fn load(
        &mut self,
        client: &NetworkClient,
        app_identity_id: &str,
        now_ms: i64,
    ) -> Task<Message> {
        self.generation += 1;
        self.loaded_app = Some(app_identity_id.to_owned());
        self.status = Status::Loading;
        let generation = self.generation;
        let preset = self.preset.unwrap_or(self.last_preset);
        let points = preset.point_count(
            ASSUMED_CHART_WIDTH_PX,
            &PointCountOptions {
                max_points: Some(MAX_POINTS),
                ..PointCountOptions::default()
            },
        );
        Task::perform(
            client.clone().traffic_history(
                app_identity_id.to_owned(),
                preset.window_ending_at(now_ms),
                points,
            ),
            move |result| Message::HistoryLoaded { generation, result },
        )
    }

    pub fn on_loaded(
        &mut self,
        generation: u64,
        result: Result<TrafficHistory, Failure>,
        unit: NetworkRateUnit,
        now_ms: i64,
        clock: &MotionClock,
    ) {
        if generation != self.generation {
            return;
        }
        match result {
            Ok(history) => {
                self.data = Some(history);
                self.status = Status::Ready;
                self.rebuild(unit, now_ms, clock);
            }
            Err(Failure::Unavailable(reason)) => self.status = Status::Unavailable(reason),
            Err(Failure::Failed(message)) => self.status = Status::Failed(message),
        }
    }

    /// Re-renders the loaded data, for a changed rate unit.
    pub fn refresh_unit(&mut self, unit: NetworkRateUnit, now_ms: i64, clock: &MotionClock) {
        if self.chart_unit.is_some_and(|shown| shown != unit) && self.data.is_some() {
            self.rebuild(unit, now_ms, clock);
        }
    }

    /// Zooms to a brushed window; no preset reads as active until one is picked again.
    pub fn brush(&mut self, window: TimeRange, clock: &MotionClock) {
        self.preset = None;
        self.chart.set_window(Some(window), clock);
    }

    fn rebuild(&mut self, unit: NetworkRateUnit, now_ms: i64, clock: &MotionClock) {
        let Some(history) = &self.data else { return };
        if self.chart_unit != Some(unit) {
            self.chart = new_chart(unit);
            self.chart_unit = Some(unit);
        }
        self.chart.set_data(chart_data(history, unit), clock);
        let window = self
            .preset
            .map(|preset| preset.window_ending_at(now_ms))
            .or_else(|| self.chart.window());
        self.chart.set_window(window, clock);
    }
}

/// Up and Down series on one shared time axis, scaled to the unit's chart scale.
pub fn chart_data(history: &TrafficHistory, unit: NetworkRateUnit) -> ChartData {
    fn scaled(points: &[SeriesPoint], unit: NetworkRateUnit) -> Vec<(i64, f32)> {
        let values: Vec<f64> = points.iter().map(|p| p.value).collect();
        let scaled = scale_network_rate_series(unit, &values).values;
        points
            .iter()
            .zip(scaled)
            .map(|(p, v)| (p.ts_unix_ms, v as f32))
            .collect()
    }

    let mut merged: BTreeMap<i64, (Option<f32>, Option<f32>)> = BTreeMap::new();
    for (ts, value) in scaled(&history.tx_bps, unit) {
        merged.entry(ts).or_default().0 = Some(value);
    }
    for (ts, value) in scaled(&history.rx_bps, unit) {
        merged.entry(ts).or_default().1 = Some(value);
    }
    let xs: Vec<i64> = merged.keys().copied().collect();
    let up = merged.values().map(|v| v.0).collect();
    let down = merged.values().map(|v| v.1).collect();
    ChartData::new(xs)
        .with_series(Series::new("Up", up))
        .with_series(Series::new("Down", down))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(ts: i64, value: f64) -> SeriesPoint {
        SeriesPoint {
            ts_unix_ms: ts,
            value,
        }
    }

    #[test]
    fn series_share_one_axis_and_leave_gaps_not_zeros() {
        let history = TrafficHistory {
            app_identity_id: Some("a".into()),
            tx_bps: vec![point(1000, 1_048_576.0), point(2000, 2_097_152.0)],
            rx_bps: vec![point(2000, 1_048_576.0), point(3000, 0.0)],
        };
        let data = chart_data(&history, NetworkRateUnit::Bytes);
        assert_eq!(data.xs, vec![1000, 2000, 3000]);
        assert_eq!(data.series[0].values, vec![Some(1.0), Some(2.0), None]);
        assert_eq!(data.series[1].values, vec![None, Some(1.0), Some(0.0)]);
    }

    #[test]
    fn bits_scale_to_megabits() {
        let history = TrafficHistory {
            app_identity_id: None,
            tx_bps: vec![point(1, 125_000.0)],
            rx_bps: vec![],
        };
        let data = chart_data(&history, NetworkRateUnit::Bits);
        assert_eq!(data.series[0].values, vec![Some(1.0)]);
    }

    #[test]
    fn effective_app_falls_back_to_the_first_listed() {
        let app = |id: &str| AppTraffic {
            app: AppRef {
                app_identity_id: id.into(),
                display_name: id.into(),
                exe_path: None,
                pid: None,
                services: vec![],
                systemd_unit: None,
            },
            tx_bps: None,
            rx_bps: None,
            bytes_sent: None,
            bytes_recv: None,
            active_flows: 0,
        };
        let apps = [app("a"), app("b")];
        let mut history = History::default();
        assert_eq!(
            history
                .effective_app(&apps)
                .map(|a| a.app_identity_id.as_str()),
            Some("a")
        );
        history.select_app("b".into());
        assert_eq!(
            history
                .effective_app(&apps)
                .map(|a| a.app_identity_id.as_str()),
            Some("b")
        );
        history.select_app("gone".into());
        assert_eq!(
            history
                .effective_app(&apps)
                .map(|a| a.app_identity_id.as_str()),
            Some("a")
        );
        assert!(history.effective_app(&[]).is_none());
    }
}
