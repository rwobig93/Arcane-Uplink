//! The per-app chart beside a system chart: stacked bars of the apps using the most CPU,
//! memory, disk or network in the window, with the remainder as "Other".

use uplink_proto::query::TimeRange;
use uplink_proto::resources::{
    ProcessHistory, ProcessHistoryQuery, ProcessIoScope, UsageMetric, MAX_PROCESS_HISTORY_BUCKETS,
    MAX_PROCESS_HISTORY_TOP,
};

use super::placement::Companion;
use crate::copy::feature_unsupported;
use crate::features::resources::live::client::Failure;
use crate::format::units::{format_resource_history_value, format_size};
use crate::kit::chart::{
    ChartColors, ChartData, ChartKind, ChartState, Series, Tone, TooltipOrder, ValueFormat, YAxis,
};
use crate::kit::focus_button::focus_button;
use crate::kit::tooltip::Tooltip;
use crate::motion::{Animate, MotionClock};
use crate::theme::{ButtonKind, Palette};
use iced::widget::{container, row, space, text, Row};
use iced::{Alignment, Element};

/// Pixels of chart width per bucket, so bars stay wide enough to hover.
const BUCKET_PX: f32 = 6.0;

/// Apps requested per chart.
const TOP_APPS: u32 = 10;

const OTHER_LABEL: &str = "Other";

pub const TURNED_OFF: &str = "Per-app history is turned off in Settings > Data storage";
pub const NO_DATA: &str = "No per-app data recorded in this range";
pub const GPU_UNAVAILABLE: &str = "Per-app GPU usage is unavailable on this driver";
pub const OWN_PROCESSES_NOTE: &str =
    "Only processes of the Arcane Uplink service user report disk activity";
pub const GPU_MEMORY_NOTE: &str = "Per-app GPU memory is dedicated usage summed per app. It can over-report on Windows (Microsoft KB4490156), so it is scaled down to keep the apps within the adapter-wide dedicated usage";

/// What the chart body shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Loading,
    Chart,
    Message(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Load {
    Loading,
    Loaded,
    Failed(String),
}

/// How a value of the chart's metric reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Percent,
    Bytes,
    BytesPerSecond,
}

impl Unit {
    fn of(metric: UsageMetric) -> Self {
        match metric {
            UsageMetric::Cpu | UsageMetric::Gpu => Self::Percent,
            UsageMetric::Memory | UsageMetric::GpuMemory => Self::Bytes,
            UsageMetric::Io | UsageMetric::Network => Self::BytesPerSecond,
        }
    }

    fn format(self, value: f64) -> String {
        match self {
            Self::Percent => format!("{}%", format_resource_history_value(value)),
            Self::Bytes => format_size(Some(value.max(0.0) as u64)),
            Self::BytesPerSecond => format!("{}/s", format_size(Some(value.max(0.0) as u64))),
        }
    }
}

/// What the GPU chart plots; the other charts have one metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuView {
    #[default]
    Utilisation,
    Memory,
}

impl GpuView {
    pub const ALL: [Self; 2] = [Self::Utilisation, Self::Memory];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Utilisation => "Utilisation",
            Self::Memory => "Memory",
        }
    }

    const fn metric(self) -> UsageMetric {
        match self {
            Self::Utilisation => UsageMetric::Gpu,
            Self::Memory => UsageMetric::GpuMemory,
        }
    }
}

/// One legend entry: the series it toggles and what it says about the window.
#[derive(Debug, Clone, PartialEq)]
struct LegendEntry {
    label: String,
    detail: String,
    /// Executable or service behind the app, shown as its hover text.
    origin: Option<String>,
}

#[derive(Debug)]
pub struct ProcessUsageChart {
    companion: Companion,
    gpu_view: GpuView,
    chart: ChartState,
    load: Load,
    /// Generation of the request last sent.
    requested: Option<u64>,
    history: Option<ProcessHistory>,
    legend: Vec<LegendEntry>,
    /// Lowercase text the filter looks through: the title and every loaded app label.
    search: String,
}

impl ProcessUsageChart {
    pub fn new(companion: Companion) -> Self {
        let mut chart = Self {
            companion,
            gpu_view: GpuView::default(),
            chart: Self::chart_state(Unit::of(companion.metric())),
            load: Load::Loading,
            requested: None,
            history: None,
            legend: Vec::new(),
            search: String::new(),
        };
        chart.refresh_search();
        chart
    }

    fn chart_state(unit: Unit) -> ChartState {
        ChartState::new(ChartKind::StackedBar)
            .with_y_axis(YAxis::AutoFromZero)
            .with_tooltip_order(TooltipOrder::ValueDesc)
            .with_tooltip_total("Total")
            .with_value_format(ValueFormat::new(move |v| unit.format(f64::from(v))))
    }

    pub fn companion(&self) -> Companion {
        self.companion
    }

    pub fn gpu_view(&self) -> GpuView {
        self.gpu_view
    }

    /// The metric the chart asks for now.
    pub fn metric(&self) -> UsageMetric {
        match self.companion {
            Companion::Gpu => self.gpu_view.metric(),
            other => other.metric(),
        }
    }

    /// Switches what the GPU chart plots. Returns whether it changed, in which case the data is
    /// dropped (its unit no longer fits) and the chart must be requested again.
    pub fn set_gpu_view(&mut self, view: GpuView) -> bool {
        if self.companion != Companion::Gpu || self.gpu_view == view {
            return false;
        }
        self.gpu_view = view;
        self.chart = Self::chart_state(Unit::of(self.metric()));
        self.history = None;
        self.legend.clear();
        self.load = Load::Loading;
        self.requested = None;
        self.refresh_search();
        true
    }

    pub fn chart(&self) -> &ChartState {
        &self.chart
    }

    pub fn chart_mut(&mut self) -> &mut ChartState {
        &mut self.chart
    }

    /// Panel title, following what the OS reports for disk activity.
    pub fn title(&self) -> &'static str {
        match self.companion {
            Companion::Cpu => "CPU by app (percent of all CPUs)",
            Companion::Memory => "Memory by app",
            Companion::Disk => match self.io_scope() {
                ProcessIoScope::AllIo => "I/O by app (disk, network and devices)",
                _ => "Disk activity by app",
            },
            Companion::Network => "Network by app",
            Companion::Gpu => "GPU by app",
        }
    }

    /// Note shown under the chart when the OS cannot report every process.
    pub fn note(&self) -> Option<&'static str> {
        match self.companion {
            Companion::Disk if self.io_scope() == ProcessIoScope::OwnProcessesOnly => {
                Some(OWN_PROCESSES_NOTE)
            }
            Companion::Gpu if self.gpu_view == GpuView::Memory => Some(GPU_MEMORY_NOTE),
            _ => None,
        }
    }

    fn io_scope(&self) -> ProcessIoScope {
        match &self.history {
            Some(history) => history.io_scope,
            None if cfg!(windows) => ProcessIoScope::AllIo,
            None => ProcessIoScope::Disk,
        }
    }

    /// Lowercase text the filter matches against.
    pub fn search_text(&self) -> &str {
        &self.search
    }

    pub fn needs_load(&self, generation: u64) -> bool {
        self.requested != Some(generation)
    }

    /// Marks a request as sent. Data already on screen stays until the reply replaces it.
    pub fn begin_load(&mut self, generation: u64) {
        self.requested = Some(generation);
        if self.history.is_none() {
            self.load = Load::Loading;
        }
    }

    /// The request for `window` on a chart `width_px` wide, within the agent's limits.
    pub fn query(&self, window: TimeRange, width_px: f32) -> ProcessHistoryQuery {
        ProcessHistoryQuery {
            metric: self.metric(),
            range: window,
            max_buckets: ((width_px / BUCKET_PX) as u32).clamp(1, MAX_PROCESS_HISTORY_BUCKETS),
            top: TOP_APPS.min(MAX_PROCESS_HISTORY_TOP),
        }
    }

    /// Stores a reply unless a newer request has superseded it.
    pub fn apply(
        &mut self,
        generation: u64,
        result: Result<ProcessHistory, Failure>,
        window: TimeRange,
        clock: &MotionClock,
    ) {
        if self.requested != Some(generation) {
            return;
        }
        match result {
            Ok(history) => {
                self.history = Some(history);
                self.load = Load::Loaded;
                self.rebuild(window, clock);
            }
            Err(failure) => self.load = Load::Failed(self.failure_message(&failure)),
        }
    }

    /// A service older than the Network and GPU queries refuses them as a bad request.
    fn failure_message(&self, failure: &Failure) -> String {
        match failure {
            Failure::Rejected { code, .. } if code == "BadRequest" => match self.companion {
                Companion::Network => feature_unsupported("network history by app"),
                Companion::Gpu => feature_unsupported("GPU history by app"),
                _ => failure.message(),
            },
            _ => failure.message(),
        }
    }

    /// What the panel shows: the chart, or the reason there is none.
    pub fn body(&self) -> Body {
        match &self.load {
            Load::Failed(message) => Body::Message(message.clone()),
            Load::Loading => Body::Loading,
            Load::Loaded => match &self.history {
                Some(history) if !history.apps.is_empty() => Body::Chart,
                // Network history comes from the flow store, which the per-app usage setting does
                // not switch off.
                Some(history) if !history.recording && self.companion != Companion::Network => {
                    Body::Message(TURNED_OFF.to_owned())
                }
                // Linux drivers without DRM fdinfo expose no per-process feed, so the agent
                // records no GPU rows; Windows always has one.
                _ if self.companion == Companion::Gpu && cfg!(target_os = "linux") => {
                    Body::Message(GPU_UNAVAILABLE.to_owned())
                }
                _ => Body::Message(NO_DATA.to_owned()),
            },
        }
    }

    /// Re-renders the stored reply for a new window.
    pub fn rebuild(&mut self, window: TimeRange, clock: &MotionClock) {
        let Some(history) = &self.history else {
            return;
        };
        let unit = Unit::of(history.metric);
        let mut data = ChartData::new(history.buckets.clone());
        let mut legend = Vec::new();
        let to_f32 = |values: &[Option<f64>]| -> Vec<Option<f32>> {
            values.iter().map(|v| v.map(|v| v as f32)).collect()
        };
        for app in &history.apps {
            data = data.with_series(Series::new(app.label.clone(), to_f32(&app.values)));
            legend.push(LegendEntry {
                label: app.label.clone(),
                detail: format!(
                    "avg {}  peak {}",
                    unit.format(app.average),
                    unit.format(app.peak)
                ),
                origin: app.service.clone().or_else(|| app.exe_path.clone()),
            });
        }
        let other: Vec<f64> = history.other.iter().flatten().copied().collect();
        if other.iter().any(|v| *v > 0.0) {
            data = data.with_series(
                Series::new(OTHER_LABEL, to_f32(&history.other))
                    .tone(Tone::Muted)
                    .pinned_last(),
            );
            legend.push(LegendEntry {
                label: OTHER_LABEL.to_owned(),
                detail: format!(
                    "avg {}  peak {}",
                    unit.format(other.iter().sum::<f64>() / other.len() as f64),
                    unit.format(other.iter().copied().fold(0.0, f64::max)),
                ),
                origin: None,
            });
        }
        self.legend = legend;
        self.chart.set_data(data, clock);
        self.chart.set_window(Some(window), clock);
        self.refresh_search();
    }

    fn refresh_search(&mut self) {
        let mut text = self.title().to_owned();
        for entry in &self.legend {
            text.push(' ');
            text.push_str(&entry.label);
        }
        self.search = text.to_lowercase();
    }

    /// One toggle per series with its window average and peak, so the numbers are readable
    /// without hovering. `on_toggle` receives the series index.
    pub fn legend<'a, M: Clone + 'a>(
        &'a self,
        p: Palette,
        on_toggle: impl Fn(usize) -> M + 'a,
    ) -> Element<'a, M> {
        let colors = ChartColors::from_palette(&p);
        let entries = self
            .chart
            .data()
            .series
            .iter()
            .zip(&self.legend)
            .enumerate()
            .map(|(i, (series, entry))| {
                let hidden = self.chart.is_hidden(i);
                let alpha = if hidden { 0.3 } else { 1.0 };
                let color = colors.resolve(series, i);
                let swatch = container(space().width(10).height(10))
                    .style(p.fill(crate::theme::color::with_alpha(color, color.a * alpha), 2.0));
                let name = text(entry.label.as_str()).size(12).color(if hidden {
                    p.text_muted
                } else {
                    p.text_secondary
                });
                let detail = text(entry.detail.as_str()).size(12).color(p.text_muted);
                let button = focus_button(
                    p,
                    row![swatch, name, detail]
                        .spacing(6)
                        .align_y(Alignment::Center),
                )
                .padding([2, 8])
                .style(p.button(ButtonKind::Ghost))
                .on_press(on_toggle(i));
                match &entry.origin {
                    Some(origin) => Tooltip::new(button, origin.as_str()).view(p),
                    None => button.into(),
                }
            });
        Row::with_children(entries).spacing(6).wrap().into()
    }
}

impl Animate for ProcessUsageChart {
    fn is_animating(&self, clock: &MotionClock) -> bool {
        self.chart.is_animating(clock)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use uplink_proto::resources::ProcessHistoryApp;

    use super::*;
    use crate::kit::range_picker::TimeRangePreset;

    fn clock() -> MotionClock {
        MotionClock::new(Instant::now(), true)
    }

    const WINDOW: TimeRange = TimeRange {
        start_unix_ms: 0,
        end_unix_ms: 30_000,
    };

    fn app(label: &str, values: &[f64]) -> ProcessHistoryApp {
        ProcessHistoryApp {
            key: label.to_lowercase(),
            label: label.to_owned(),
            kind: "app".into(),
            exe_path: Some(format!("C:\\bin\\{label}.exe")),
            service: None,
            average: values.iter().sum::<f64>() / values.len() as f64,
            peak: values.iter().copied().fold(0.0, f64::max),
            values: values.iter().map(|v| Some(*v)).collect(),
        }
    }

    fn history(apps: Vec<ProcessHistoryApp>, recording: bool) -> ProcessHistory {
        ProcessHistory {
            metric: UsageMetric::Cpu,
            bucket_ms: 10_000,
            buckets: vec![0, 10_000, 20_000],
            apps,
            other: vec![Some(1.0), Some(2.0), Some(0.0)],
            total: vec![Some(10.0); 3],
            io_scope: ProcessIoScope::AllIo,
            recording,
        }
    }

    fn loaded(chart: &mut ProcessUsageChart, history: ProcessHistory) {
        chart.begin_load(1);
        chart.apply(1, Ok(history), WINDOW, &clock());
    }

    #[test]
    fn three_apps_become_three_series_with_other_pinned_last() {
        let mut chart = ProcessUsageChart::new(Companion::Cpu);
        loaded(
            &mut chart,
            history(
                vec![
                    app("Alpha", &[5.0, 4.0, 3.0]),
                    app("Beta", &[2.0, 2.0, 2.0]),
                    app("Gamma", &[1.0, 1.0, 1.0]),
                ],
                true,
            ),
        );
        let series = &chart.chart().data().series;
        assert_eq!(series.len(), 4);
        assert_eq!(
            series.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(),
            ["Alpha", "Beta", "Gamma", "Other"]
        );
        assert!(series[3].pinned_last);
        assert!(series[..3].iter().all(|s| !s.pinned_last));
        assert_eq!(chart.body(), Body::Chart);
        assert_eq!(chart.legend[0].detail, "avg 4%  peak 5%");
        assert_eq!(
            chart.legend[0].origin.as_deref(),
            Some("C:\\bin\\Alpha.exe")
        );
    }

    #[test]
    fn recording_off_without_data_says_where_to_turn_it_on() {
        let mut chart = ProcessUsageChart::new(Companion::Memory);
        loaded(&mut chart, history(Vec::new(), false));
        assert_eq!(chart.body(), Body::Message(TURNED_OFF.to_owned()));
    }

    #[test]
    fn recording_on_without_data_says_nothing_was_recorded() {
        let mut chart = ProcessUsageChart::new(Companion::Memory);
        loaded(&mut chart, history(Vec::new(), true));
        assert_eq!(chart.body(), Body::Message(NO_DATA.to_owned()));
    }

    #[test]
    fn data_recorded_before_recording_was_turned_off_still_shows() {
        let mut chart = ProcessUsageChart::new(Companion::Cpu);
        loaded(
            &mut chart,
            history(vec![app("Alpha", &[1.0, 1.0, 1.0])], false),
        );
        assert_eq!(chart.body(), Body::Chart);
    }

    #[test]
    fn a_failure_shows_its_message() {
        let mut chart = ProcessUsageChart::new(Companion::Cpu);
        chart.begin_load(1);
        chart.apply(1, Err(Failure::Failed("boom".into())), WINDOW, &clock());
        assert_eq!(
            chart.body(),
            Body::Message(Failure::Failed("boom".into()).message())
        );
    }

    #[test]
    fn network_by_app_asks_for_the_network_metric_in_bytes_per_second() {
        let mut chart = ProcessUsageChart::new(Companion::Network);
        assert_eq!(chart.title(), "Network by app");
        assert_eq!(chart.query(WINDOW, 600.0).metric, UsageMetric::Network);
        let mut reply = history(vec![app("Curl", &[2048.0, 2048.0, 2048.0])], false);
        reply.metric = UsageMetric::Network;
        loaded(&mut chart, reply);
        assert_eq!(chart.body(), Body::Chart);
        assert_eq!(chart.legend[0].detail, "avg 2.0 KiB/s  peak 2.0 KiB/s");
    }

    #[test]
    fn network_without_data_is_empty_not_turned_off() {
        let mut chart = ProcessUsageChart::new(Companion::Network);
        loaded(&mut chart, history(Vec::new(), false));
        assert_eq!(chart.body(), Body::Message(NO_DATA.to_owned()));
    }

    #[test]
    fn an_older_service_refusing_the_network_query_asks_for_an_update() {
        let refused = || Failure::rejected("BadRequest", "unknown variant `Network`");
        let mut chart = ProcessUsageChart::new(Companion::Network);
        chart.begin_load(1);
        chart.apply(1, Err(refused()), WINDOW, &clock());
        assert_eq!(
            chart.body(),
            Body::Message(feature_unsupported("network history by app"))
        );

        let mut cpu = ProcessUsageChart::new(Companion::Cpu);
        cpu.begin_load(1);
        cpu.apply(1, Err(refused()), WINDOW, &clock());
        assert_eq!(cpu.body(), Body::Message(refused().message()));
    }

    #[test]
    fn gpu_by_app_toggles_between_utilisation_percent_and_memory_bytes() {
        let mut chart = ProcessUsageChart::new(Companion::Gpu);
        assert_eq!(chart.title(), "GPU by app");
        assert_eq!(chart.query(WINDOW, 600.0).metric, UsageMetric::Gpu);
        assert_eq!(chart.note(), None);
        let mut reply = history(vec![app("Game", &[50.0, 50.0, 50.0])], true);
        reply.metric = UsageMetric::Gpu;
        loaded(&mut chart, reply);
        assert_eq!(chart.legend[0].detail, "avg 50%  peak 50%");

        assert!(chart.set_gpu_view(GpuView::Memory));
        assert!(!chart.set_gpu_view(GpuView::Memory));
        assert_eq!(chart.body(), Body::Loading);
        assert!(chart.needs_load(1));
        assert_eq!(chart.query(WINDOW, 600.0).metric, UsageMetric::GpuMemory);
        assert_eq!(chart.note(), Some(GPU_MEMORY_NOTE));
        let mut reply = history(vec![app("Game", &[2048.0, 2048.0, 2048.0])], true);
        reply.metric = UsageMetric::GpuMemory;
        loaded(&mut chart, reply);
        assert_eq!(chart.legend[0].detail, "avg 2.0 KiB  peak 2.0 KiB");
    }

    #[test]
    fn only_the_gpu_chart_has_a_view_to_switch() {
        let mut chart = ProcessUsageChart::new(Companion::Cpu);
        assert!(!chart.set_gpu_view(GpuView::Memory));
        assert_eq!(chart.query(WINDOW, 600.0).metric, UsageMetric::Cpu);
    }

    #[test]
    fn gpu_without_data_is_empty_and_an_older_service_asks_for_an_update() {
        let mut chart = ProcessUsageChart::new(Companion::Gpu);
        let expected = if cfg!(target_os = "linux") {
            "Per-app GPU usage is unavailable on this driver"
        } else {
            NO_DATA
        };
        loaded(&mut chart, history(Vec::new(), true));
        assert_eq!(chart.body(), Body::Message(expected.to_owned()));
        chart.set_gpu_view(GpuView::Memory);
        loaded(&mut chart, history(Vec::new(), true));
        assert_eq!(chart.body(), Body::Message(expected.to_owned()));

        let refused = Failure::rejected("BadRequest", "unknown variant `Gpu`");
        let mut chart = ProcessUsageChart::new(Companion::Gpu);
        chart.begin_load(1);
        chart.apply(1, Err(refused), WINDOW, &clock());
        assert_eq!(
            chart.body(),
            Body::Message(feature_unsupported("GPU history by app"))
        );
    }

    #[test]
    fn replies_to_superseded_requests_are_dropped() {
        let mut chart = ProcessUsageChart::new(Companion::Cpu);
        chart.begin_load(2);
        chart.apply(
            1,
            Ok(history(vec![app("Alpha", &[1.0, 1.0, 1.0])], true)),
            WINDOW,
            &clock(),
        );
        assert_eq!(chart.body(), Body::Loading);
        assert!(chart.chart().data().series.is_empty());
    }

    #[test]
    fn the_filter_finds_the_chart_by_title_and_loaded_app_labels() {
        let mut chart = ProcessUsageChart::new(Companion::Cpu);
        assert!(chart.search_text().contains("cpu by app"));
        loaded(
            &mut chart,
            history(vec![app("Chrome", &[1.0, 1.0, 1.0])], true),
        );
        assert!(chart.search_text().contains("chrome"));
        assert!(chart.search_text().contains("other"));
    }

    #[test]
    fn titles_follow_the_io_scope() {
        let mut chart = ProcessUsageChart::new(Companion::Disk);
        for (scope, title, note) in [
            (
                ProcessIoScope::AllIo,
                "I/O by app (disk, network and devices)",
                None,
            ),
            (ProcessIoScope::Disk, "Disk activity by app", None),
            (
                ProcessIoScope::OwnProcessesOnly,
                "Disk activity by app",
                Some(OWN_PROCESSES_NOTE),
            ),
        ] {
            let mut reply = history(Vec::new(), true);
            reply.io_scope = scope;
            chart.requested = None;
            loaded(&mut chart, reply);
            assert_eq!(chart.title(), title);
            assert_eq!(chart.note(), note);
        }
        assert_eq!(
            ProcessUsageChart::new(Companion::Cpu).title(),
            "CPU by app (percent of all CPUs)"
        );
    }

    #[test]
    fn requests_stay_within_the_agent_limits_for_every_preset() {
        let chart = ProcessUsageChart::new(Companion::Cpu);
        for preset in TimeRangePreset::ALL {
            let window = preset.window_ending_at(1_000_000_000_000);
            let query = chart.query(window, 600.0);
            assert_eq!(query.max_buckets, 100);
            assert_eq!(query.top, 10);
            assert_eq!(query.validate(), Ok(()), "{window:?}");
        }
        assert_eq!(chart.query(WINDOW, 1_000_000.0).max_buckets, 1_000);
        assert_eq!(chart.query(WINDOW, 0.0).max_buckets, 1);
    }
}
