//! Per-app traffic history: the selected app and range, the query, and the chart it feeds.

use std::collections::BTreeMap;

use iced::Task;
use uplink_proto::network::{AppRef, TrafficHistory};
use uplink_proto::query::{EventQuery, SeriesPoint, TimeRange, MAX_EVENTS_LIMIT};

use super::client::{Failure, NetworkClient};
use super::view::AppChoice;
use super::Message;
use crate::config::NetworkRateUnit;
use crate::format::rate::scale_network_rate_series;
use crate::kit::chart::{
    ChartData, ChartKind, ChartState, PointCountOptions, Series, ValueFormat, YAxis,
};
use crate::kit::combobox::{ComboboxMessage, ComboboxState};
use crate::kit::range_picker::TimeRangePreset;
use crate::motion::MotionClock;
use crate::shell::selection::position_of_name;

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

/// Id of the entry that clears the selection; real app ids are never empty.
const ALL_APPS_ID: &str = "";

/// The app a navigation opens the history on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryScope {
    pub app_identity_id: String,
    pub display_name: String,
}

pub struct History {
    picker: ComboboxState<AppChoice>,
    apps_generation: u64,
    /// Why the last app list request failed; the picker keeps its previous options.
    apps_error: Option<String>,
    /// The chart's subject as last requested; the inner `None` is the total series.
    loaded: Option<Option<String>>,
    preset: Option<TimeRangePreset>,
    last_preset: TimeRangePreset,
    chart: ChartState,
    chart_unit: Option<NetworkRateUnit>,
    data: Option<TrafficHistory>,
    status: Status,
    generation: u64,
}

impl std::fmt::Debug for History {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("History")
            .field("selected_app", &self.selected_app())
            .field("loaded", &self.loaded)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

fn all_apps_choice() -> AppChoice {
    AppChoice {
        id: ALL_APPS_ID.to_owned(),
        name: "All apps".to_owned(),
    }
}

impl Default for History {
    fn default() -> Self {
        Self {
            picker: ComboboxState::new(vec![all_apps_choice()]),
            apps_generation: 0,
            apps_error: None,
            loaded: None,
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

    pub fn picker(&self) -> &ComboboxState<AppChoice> {
        &self.picker
    }

    /// The listed app called `name`, matched ignoring case, exact before prefix; `None` while
    /// only the "All apps" entry is listed.
    pub fn app_named(&self, name: &str) -> Option<&AppChoice> {
        let apps: Vec<&AppChoice> = self
            .picker
            .options()
            .iter()
            .filter(|choice| choice.id != ALL_APPS_ID)
            .collect();
        position_of_name(apps.iter().map(|choice| choice.name.as_str()), name).map(|i| apps[i])
    }

    /// Whether the app list has been read, so a missing name is final.
    pub fn apps_listed(&self) -> bool {
        self.picker.options().len() > 1 || self.apps_error.is_some()
    }

    pub fn apps_error(&self) -> Option<&str> {
        self.apps_error.as_deref()
    }

    /// Id of the chosen app; `None` shows the total series.
    pub fn selected_app(&self) -> Option<&str> {
        self.picker
            .selected()
            .map(|choice| choice.id.as_str())
            .filter(|id| *id != ALL_APPS_ID)
    }

    /// Name shown in the chart title.
    pub fn selected_name(&self) -> &str {
        self.picker
            .selected()
            .filter(|choice| choice.id != ALL_APPS_ID)
            .map_or("All apps", |choice| choice.name.as_str())
    }

    /// Applies a picker message; choosing the clear entry returns to the total.
    pub fn update_picker(&mut self, message: ComboboxMessage<AppChoice>) {
        match message {
            ComboboxMessage::Selected(choice) if choice.id == ALL_APPS_ID => {
                self.picker.select(None);
            }
            other => self.picker.update(other),
        }
    }

    /// Scopes the history to one app, listing it when the fetched options omit it so the
    /// picker can show its name.
    pub fn select_app(&mut self, id: String, name: String) {
        let choice = AppChoice { id, name };
        if !self
            .picker
            .options()
            .iter()
            .any(|option| option.id == choice.id)
        {
            let mut options = self.picker.options().to_vec();
            options.push(choice.clone());
            self.picker.set_options(options);
        }
        self.picker.select(Some(choice));
    }

    /// Returns to the total series.
    pub fn clear_scope(&mut self) {
        self.update_picker(ComboboxMessage::Selected(all_apps_choice()));
    }

    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub fn apps_generation(&self) -> u64 {
        self.apps_generation
    }

    /// A chosen app has no traffic in the loaded range.
    pub fn scope_is_empty(&self) -> bool {
        self.selected_app().is_some()
            && matches!(self.status, Status::Ready)
            && self.chart.data().xs.is_empty()
    }

    pub fn select_preset(&mut self, preset: TimeRangePreset) {
        self.preset = Some(preset);
        self.last_preset = preset;
    }

    /// Whether the chart shows (or is loading) something other than the chosen subject.
    pub fn needs_load(&self) -> bool {
        self.loaded.as_ref().map(|id| id.as_deref()) != Some(self.selected_app())
    }

    pub fn clear(&mut self) {
        self.loaded = None;
        self.status = Status::Idle;
    }

    /// Fetches the apps with traffic in the active range.
    pub fn load_apps(&mut self, client: &NetworkClient, now_ms: i64) -> Task<Message> {
        self.apps_generation += 1;
        let generation = self.apps_generation;
        let range = self
            .preset
            .unwrap_or(self.last_preset)
            .window_ending_at(now_ms);
        Task::perform(
            client
                .clone()
                .apps(EventQuery::new(range, MAX_EVENTS_LIMIT)),
            move |result| Message::HistoryApps { generation, result },
        )
    }

    /// Replaces the listed apps; the selection stays even when the new list omits it.
    pub fn on_apps(&mut self, generation: u64, result: Result<Vec<AppRef>, Failure>) {
        if generation != self.apps_generation {
            return;
        }
        let apps = match result {
            Ok(apps) => apps,
            Err(failure) => {
                self.apps_error = Some(failure.message());
                return;
            }
        };
        self.apps_error = None;
        let mut options = vec![all_apps_choice()];
        options.extend(apps.iter().map(AppChoice::from));
        self.picker.set_options(options);
    }

    /// Queries the history of `app_identity_id` over the active range.
    pub fn load(&mut self, client: &NetworkClient, now_ms: i64) -> Task<Message> {
        self.generation += 1;
        let app_identity_id = self.selected_app().map(str::to_owned);
        self.loaded = Some(app_identity_id.clone());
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
                app_identity_id,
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
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        match result {
            Ok(history) => {
                self.data = Some(history);
                self.status = Status::Ready;
                self.rebuild(unit, now_ms, clock);
                true
            }
            Err(failure) if failure.is_unavailable() => {
                self.status = Status::Unavailable(failure.message());
                false
            }
            Err(failure) => {
                self.status = Status::Failed(failure.message());
                false
            }
        }
    }

    /// The window the chart shows: the active preset's, else the brushed one.
    pub fn visible_range(&self, now_ms: i64) -> Option<TimeRange> {
        self.preset
            .map(|preset| preset.window_ending_at(now_ms))
            .or_else(|| self.chart.window())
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
    let combined = merged
        .values()
        .map(|&(tx, rx)| match (tx, rx) {
            (None, None) => None,
            (tx, rx) => Some(tx.unwrap_or(0.0) + rx.unwrap_or(0.0)),
        })
        .collect();
    ChartData::new(xs)
        .with_series(Series::new("Upload", up))
        .with_series(Series::new("Download", down))
        .with_series(Series::new("Combined", combined))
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
    fn combined_sums_sides_and_counts_one_missing_side_as_zero() {
        let history = TrafficHistory {
            app_identity_id: Some("a".into()),
            tx_bps: vec![point(1000, 1_048_576.0), point(2000, 2_097_152.0)],
            rx_bps: vec![point(2000, 1_048_576.0), point(3000, 1_048_576.0)],
        };
        let data = chart_data(&history, NetworkRateUnit::Bytes);
        let labels: Vec<&str> = data.series.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, vec!["Upload", "Download", "Combined"]);
        assert_eq!(data.series[2].values, vec![Some(1.0), Some(3.0), Some(1.0)]);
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

    fn app(id: &str, name: &str) -> AppRef {
        AppRef {
            app_identity_id: id.into(),
            display_name: name.into(),
            exe_path: None,
            pid: None,
            services: vec![],
            systemd_unit: None,
            system_process: false,
        }
    }

    fn choice(id: &str, name: &str) -> AppChoice {
        AppChoice {
            id: id.into(),
            name: name.into(),
        }
    }

    fn fetched(history: &mut History, generation: u64, apps: Vec<AppRef>) {
        history.apps_generation = generation;
        history.on_apps(generation, Ok(apps));
    }

    #[test]
    fn selection_survives_a_new_list_that_omits_it() {
        let mut history = History::default();
        fetched(&mut history, 1, vec![app("a", "Alpha"), app("b", "Beta")]);
        history.update_picker(ComboboxMessage::Selected(choice("b", "Beta")));
        assert_eq!(history.selected_app(), Some("b"));
        fetched(&mut history, 2, vec![app("a", "Alpha")]);
        assert_eq!(history.selected_app(), Some("b"));
        assert_eq!(history.selected_name(), "Beta");
        history.select_preset(TimeRangePreset::OneHour);
        assert_eq!(history.selected_app(), Some("b"));
    }

    #[test]
    fn fetched_list_replaces_the_options() {
        let mut history = History::default();
        fetched(&mut history, 1, vec![app("a", "Alpha")]);
        fetched(&mut history, 2, vec![app("b", "Beta"), app("c", "Gamma")]);
        let names: Vec<&str> = history
            .picker()
            .options()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["All apps", "Beta", "Gamma"]);
    }

    #[test]
    fn stale_and_failed_replies_are_ignored() {
        let mut history = History {
            apps_generation: 2,
            ..History::default()
        };
        history.on_apps(1, Ok(vec![app("a", "Alpha")]));
        assert_eq!(history.picker().options().len(), 1);
        assert_eq!(history.apps_error(), None);
        history.on_apps(2, Err(Failure::Failed("x".into())));
        assert_eq!(history.picker().options().len(), 1);
        assert!(history.apps_error().is_some());
        history.on_apps(1, Err(Failure::Failed("stale".into())));
        assert_ne!(history.apps_error(), Some("stale"));
        history.on_apps(2, Ok(vec![app("a", "Alpha")]));
        assert_eq!(history.apps_error(), None);
        assert_eq!(history.picker().options().len(), 2);
    }

    #[test]
    fn clear_entry_returns_to_the_total() {
        let mut history = History::default();
        assert!(history.needs_load());
        history.update_picker(ComboboxMessage::Selected(choice("a", "Alpha")));
        history.loaded = Some(Some("a".into()));
        assert!(!history.needs_load());
        history.update_picker(ComboboxMessage::Selected(all_apps_choice()));
        assert_eq!(history.selected_app(), None);
        assert_eq!(history.selected_name(), "All apps");
        assert!(history.needs_load());
    }

    #[test]
    fn a_selected_app_missing_from_the_options_keeps_its_name_and_survives_a_new_list() {
        let mut history = History::default();
        fetched(&mut history, 1, vec![app("a", "Alpha")]);
        history.select_app("z".into(), "Zeta".into());
        assert_eq!(history.selected_app(), Some("z"));
        assert_eq!(history.selected_name(), "Zeta");
        assert!(history.needs_load());
        fetched(&mut history, 2, vec![app("a", "Alpha")]);
        assert_eq!(history.selected_app(), Some("z"));
        assert_eq!(history.selected_name(), "Zeta");
    }

    #[test]
    fn clearing_the_scope_returns_to_the_total_and_reloads() {
        let mut history = History::default();
        history.select_app("z".into(), "Zeta".into());
        history.loaded = Some(Some("z".into()));
        assert!(!history.needs_load());
        history.clear_scope();
        assert_eq!(history.selected_app(), None);
        assert!(history.needs_load());
    }

    #[test]
    fn picker_filters_by_case_insensitive_substring() {
        let mut history = History::default();
        fetched(
            &mut history,
            1,
            vec![app("a", "Firefox"), app("b", "Steam")],
        );
        let hits = history.picker().matching("FIRE");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "a");
    }
}
