//! Waiting tab: one card per resource (current `some avg10` bar, the 10 s / 1 min / 5 min
//! averages, `full` where the source has it and the raw Windows counters) plus a stored history
//! chart per resource.

use std::collections::HashMap;

use iced::widget::{button, column, row, space, text, Row};
use iced::{Element, Length, Task};
use uplink_proto::query::UnixMs;
use uplink_proto::resources::{
    PressureDetail, PressureResource, PressureSource, PressureStats, PressureWindows,
    ResourceMetric, SeriesHistory, SeriesKey, WindowsPressureFacts,
};

use super::client::{Failure, ResourcesClient};
use crate::format::units::{format_resource_history_value, format_size, metric_panel_title};
use crate::kit::bar::BarState;
use crate::kit::chart::{
    ChartData, ChartKind, ChartState, PointCountOptions, Series, Tone, ValueFormat, YAxis,
};
use crate::kit::empty_state::EmptyState;
use crate::kit::field_list::FieldList;
use crate::kit::focus_button::focus_button;
use crate::kit::icon::Icon;
use crate::kit::panel::Panel;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::tooltip::Tooltip;
use crate::motion::{Animate, MotionClock};
use crate::theme::Palette;
use uplink_core::time::now_unix_ms;

/// Pixel width history requests are sized for; the chart fills whatever the window gives it.
const CHART_WIDTH_PX: f32 = 900.0;
const CHART_HEIGHT: f32 = 120.0;
const DEFAULT_RANGE: TimeRangePreset = TimeRangePreset::OneHour;

const CAPTION: &str = "Share of time programs waited for this resource";
const WINDOWS_CAPTION: &str = "Windows has no pressure stall information; \
these are estimates from Windows performance counters.";
const UNAVAILABLE_TITLE: &str = "Waiting information is not available";
const UNAVAILABLE_FALLBACK: &str =
    "This computer does not report how long programs wait for the processor, memory or disk.";

/// The resources a pressure reading covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    Cpu,
    Memory,
    Disk,
}

impl Waiting {
    pub const ALL: [Waiting; 3] = [Self::Cpu, Self::Memory, Self::Disk];

    /// Card and chart title; Windows values are estimates and say so.
    pub const fn title(self, estimate: bool) -> &'static str {
        match (self, estimate) {
            (Self::Cpu, false) => "CPU waiting",
            (Self::Cpu, true) => "CPU waiting (estimate)",
            (Self::Memory, false) => "Memory waiting",
            (Self::Memory, true) => "Memory waiting (estimate)",
            (Self::Disk, false) => "Disk waiting",
            (Self::Disk, true) => "Disk waiting (estimate)",
        }
    }

    const fn some_metric(self) -> ResourceMetric {
        match self {
            Self::Cpu => ResourceMetric::PressureCpuSomeAvg10,
            Self::Memory => ResourceMetric::PressureMemorySomeAvg10,
            Self::Disk => ResourceMetric::PressureIoSomeAvg10,
        }
    }

    /// Only memory and disk have a stored `full` series; system-wide CPU `full` is undefined.
    const fn full_metric(self) -> Option<ResourceMetric> {
        match self {
            Self::Cpu => None,
            Self::Memory => Some(ResourceMetric::PressureMemoryFullAvg10),
            Self::Disk => Some(ResourceMetric::PressureIoFullAvg10),
        }
    }

    fn resource(self, detail: &PressureDetail) -> &PressureResource {
        match self {
            Self::Cpu => &detail.cpu,
            Self::Memory => &detail.memory,
            Self::Disk => &detail.io,
        }
    }
}

/// What each reading measures, by where it was taken.
pub struct PressureExplanation;

impl PressureExplanation {
    pub const fn text(source: PressureSource, resource: Waiting) -> &'static str {
        match (source, resource) {
            (PressureSource::LinuxSystem, Waiting::Cpu) => {
                "Linux pressure stall information for the whole system: the share of time at least one task waited for the processor."
            }
            (PressureSource::LinuxSystem, Waiting::Memory) => {
                "Linux pressure stall information for the whole system: the share of time at least one task waited for memory."
            }
            (PressureSource::LinuxSystem, Waiting::Disk) => {
                "Linux pressure stall information for the whole system: the share of time at least one task waited for the disk."
            }
            (PressureSource::LinuxCgroup, Waiting::Cpu) => {
                "Linux pressure stall information for the container or service group Arcane Uplink runs in: the share of time at least one task waited for the processor."
            }
            (PressureSource::LinuxCgroup, Waiting::Memory) => {
                "Linux pressure stall information for the container or service group Arcane Uplink runs in: the share of time at least one task waited for memory."
            }
            (PressureSource::LinuxCgroup, Waiting::Disk) => {
                "Linux pressure stall information for the container or service group Arcane Uplink runs in: the share of time at least one task waited for the disk."
            }
            (PressureSource::WindowsEstimate, Waiting::Cpu) => {
                "Estimate: share of samples in which a thread was ready to run but no processor was free (Processor Queue Length)."
            }
            (PressureSource::WindowsEstimate, Waiting::Memory) => {
                "Estimate: share of time spent reading memory pages back from disk (hard page faults x disk read time)."
            }
            (PressureSource::WindowsEstimate, Waiting::Disk) => {
                "Estimate: share of time the busiest disk had requests in flight."
            }
        }
    }
}

/// The raw Windows counters behind one card, as label and value rows.
fn facts_rows(resource: Waiting, facts: &WindowsPressureFacts) -> Vec<(String, String)> {
    let number = |value: Option<f64>, suffix: &str| {
        value.map_or_else(|| "-".to_owned(), |v| format!("{v:.1}{suffix}"))
    };
    match resource {
        Waiting::Cpu => vec![(
            "Threads waiting for a processor".to_owned(),
            format!(
                "{} ({} processors)",
                number(facts.processor_queue_length, ""),
                facts.logical_cpus
            ),
        )],
        Waiting::Memory => vec![
            (
                "Pages read back from disk".to_owned(),
                format!(
                    "{}/s at {}",
                    number(facts.page_reads_per_sec, ""),
                    number(facts.disk_read_latency_ms, " ms")
                ),
            ),
            (
                "Commit".to_owned(),
                format!(
                    "{} of {}",
                    format_size(facts.commit_used_bytes),
                    format_size(facts.commit_limit_bytes)
                ),
            ),
            (
                "Available memory".to_owned(),
                format_size(facts.available_bytes),
            ),
        ],
        Waiting::Disk => vec![(
            "Busiest disk".to_owned(),
            match &facts.busiest_disk {
                Some(name) => format!("{name}, {} busy", number(facts.busiest_disk_busy_pct, "%")),
                None => "-".to_owned(),
            },
        )],
    }
}

fn windows_line(prefix: &str, windows: &PressureWindows) -> String {
    format!(
        "{prefix}10 s {:.1}%   1 min {:.1}%   5 min {:.1}%",
        windows.avg10, windows.avg60, windows.avg300
    )
}

#[derive(Debug, Clone)]
pub enum Message {
    Range(TimeRangePreset),
    /// Shows or hides the explanation under a card; reachable from the keyboard.
    ToggleExplanation(usize),
    Loaded {
        generation: u64,
        index: usize,
        /// `true` for the `full` series of the resource, `false` for `some`.
        full: bool,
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
    kind: Waiting,
    bar: BarState,
    value: Option<f32>,
    chart: ChartState,
    history: History,
    /// Replies of the current load, `some` then `full`.
    loaded: [Option<Result<SeriesHistory, Failure>>; 2],
    wanted: [bool; 2],
    explanation_shown: bool,
}

impl Metric {
    fn new(kind: Waiting) -> Self {
        Self {
            kind,
            bar: BarState::new(0.0, Tone::Accent),
            value: None,
            chart: ChartState::new(ChartKind::Area)
                .with_y_axis(YAxis::AutoFromZero)
                .with_value_format(ValueFormat::new(|v| {
                    format!("{}%", format_resource_history_value(f64::from(v)))
                })),
            history: History::Loading,
            loaded: [None, None],
            wanted: [true, kind.full_metric().is_some()],
            explanation_shown: false,
        }
    }
}

/// Whether the agent reports pressure at all.
#[derive(Debug, Clone, PartialEq)]
enum Availability {
    Unknown,
    Available,
    Unavailable(Option<String>),
}

#[derive(Debug)]
pub struct State {
    range: TimeRangePreset,
    generation: u64,
    gauges: [Metric; 3],
    availability: Availability,
    detail: Option<PressureDetail>,
    source: PressureSource,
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
            gauges: Waiting::ALL.map(Metric::new),
            availability: Availability::Unknown,
            detail: None,
            // Agents that predate the detail only ever reported Linux system-wide pressure.
            source: PressureSource::LinuxSystem,
        }
    }

    /// Whether the waiting values come from Windows estimates.
    pub fn is_estimate(&self) -> bool {
        self.estimate()
    }

    fn estimate(&self) -> bool {
        self.source == PressureSource::WindowsEstimate
    }

    /// Records whether the agent reports pressure and, when it does not, why.
    pub fn set_availability(&mut self, available: bool, requires: Option<&str>) {
        self.availability = if available {
            Availability::Available
        } else {
            Availability::Unavailable(requires.map(str::to_owned))
        };
    }

    /// Takes the live pressure reading; `None` while unknown.
    pub fn observe(&mut self, pressure: Option<&PressureStats>, clock: &MotionClock) {
        self.detail = pressure.and_then(|p| p.detail.clone());
        if let Some(detail) = &self.detail {
            self.source = detail.source;
        }
        let values = pressure.map(|p| [p.cpu_some_avg10, p.memory_some_avg10, p.io_some_avg10]);
        for (i, gauge) in self.gauges.iter_mut().enumerate() {
            // A resource whose counters failed has no `some` reading in the detail even though
            // the flat value reads zero.
            let measured = self
                .detail
                .as_ref()
                .is_none_or(|detail| gauge.kind.resource(detail).some.is_some());
            gauge.value = values
                .map(|v| v[i])
                .filter(|v| measured && v.is_finite())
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
        let now = now_unix_ms();
        let range = self.range.window_ending_at(now);
        let points = self
            .range
            .point_count(CHART_WIDTH_PX, &PointCountOptions::default());
        let estimate = self.estimate();
        let mut tasks = Vec::new();
        for (index, gauge) in self.gauges.iter_mut().enumerate() {
            gauge.history = History::Loading;
            gauge.loaded = [None, None];
            // Windows has no `full` series.
            let full_metric = gauge.kind.full_metric().filter(|_| !estimate);
            gauge.wanted = [true, full_metric.is_some()];
            let requests = std::iter::once((false, gauge.kind.some_metric()))
                .chain(full_metric.map(|metric| (true, metric)));
            for (full, metric) in requests {
                let series = SeriesKey::new(metric, None);
                tasks.push(Task::perform(
                    client.clone().history(series, range, points),
                    move |result| Message::Loaded {
                        generation,
                        index,
                        full,
                        result,
                    },
                ));
            }
        }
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
            Message::ToggleExplanation(index) => {
                if let Some(gauge) = self.gauges.get_mut(index) {
                    gauge.explanation_shown = !gauge.explanation_shown;
                }
                Task::none()
            }
            Message::Loaded {
                generation,
                index,
                full,
                result,
            } => {
                self.apply(generation, index, full, result, clock);
                Task::none()
            }
        }
    }

    /// Stores a history reply unless a newer load has superseded it; the chart is built once
    /// every requested series has answered.
    fn apply(
        &mut self,
        generation: u64,
        index: usize,
        full: bool,
        result: Result<SeriesHistory, Failure>,
        clock: &MotionClock,
    ) {
        if generation != self.generation {
            return;
        }
        let now = now_unix_ms();
        let window = self.range.window_ending_at(now);
        let estimate = self.estimate();
        let Some(gauge) = self.gauges.get_mut(index) else {
            return;
        };
        gauge.loaded[usize::from(full)] = Some(result);
        let pending = gauge
            .loaded
            .iter()
            .zip(gauge.wanted)
            .any(|(reply, wanted)| wanted && reply.is_none());
        if pending {
            return;
        }
        match gauge.loaded[0].clone() {
            Some(Ok(some)) => {
                let xs: Vec<UnixMs> = some.points.iter().map(|p| p.ts_unix_ms).collect();
                let column = |history: &SeriesHistory| -> Vec<Option<f32>> {
                    history
                        .points
                        .iter()
                        .map(|p| Some(p.value as f32).filter(|v| v.is_finite()))
                        .collect()
                };
                let mut data = ChartData::new(xs)
                    .with_series(Series::new(gauge.kind.title(estimate), column(&some)));
                if let Some(Ok(full_history)) = &gauge.loaded[1] {
                    let by_ts: HashMap<UnixMs, f32> = full_history
                        .points
                        .iter()
                        .filter(|p| p.value.is_finite())
                        .map(|p| (p.ts_unix_ms, p.value as f32))
                        .collect();
                    let values: Vec<Option<f32>> = some
                        .points
                        .iter()
                        .map(|p| by_ts.get(&p.ts_unix_ms).copied())
                        .collect();
                    if values.iter().any(Option::is_some) {
                        data = data.with_series(Series::new("All work stalled", values));
                    }
                }
                gauge.chart.set_data(data, clock);
                gauge.chart.set_window(Some(window), clock);
                gauge.history = History::Ready;
            }
            Some(Err(failure)) => gauge.history = History::Unavailable(failure.message()),
            None => {}
        }
    }

    fn card<'a>(
        &'a self,
        index: usize,
        gauge: &'a Metric,
        p: Palette,
        clock: &MotionClock,
    ) -> Element<'a, Message> {
        let estimate = self.estimate();
        let explanation = PressureExplanation::text(self.source, gauge.kind);
        let reading = gauge
            .value
            .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}%"));
        let info = Tooltip::new(
            focus_button(p, Icon::Info.view(14.0, p.text_muted))
                .padding(2)
                .style(|_, _| button::Style::default())
                .on_press(Message::ToggleExplanation(index)),
            explanation,
        )
        .view(p);
        let mut body = column![
            row![
                text(gauge.kind.title(estimate))
                    .size(12)
                    .color(p.text_secondary),
                info,
                space().width(Length::Fill),
                text(reading).size(18).color(p.text),
            ]
            .spacing(6)
            .align_y(iced::Alignment::Center),
            gauge.bar.view(clock, &p).thickness(8.0),
        ]
        .spacing(8);
        if gauge.explanation_shown {
            body = body.push(text(explanation).size(11).color(p.text_muted));
        }
        if let Some(detail) = &self.detail {
            let resource = gauge.kind.resource(detail);
            if let Some(some) = &resource.some {
                body = body.push(
                    text(windows_line("", some))
                        .size(12)
                        .color(p.text_secondary),
                );
            }
            if let Some(full) = &resource.full {
                body = body.push(
                    text(windows_line("All work stalled: ", full))
                        .size(12)
                        .color(p.text_secondary),
                );
            }
            if let Some(facts) = &detail.windows {
                body = body.push(FieldList::new(facts_rows(gauge.kind, facts)).view(p));
            }
        }
        Panel::new(body).width(Length::FillPortion(1)).view(p)
    }

    pub fn view<'a>(&'a self, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
        if let Availability::Unavailable(reason) = &self.availability {
            return EmptyState::new(UNAVAILABLE_TITLE)
                .description(reason.as_deref().unwrap_or(UNAVAILABLE_FALLBACK))
                .view(p);
        }
        let estimate = self.estimate();
        let cards = self
            .gauges
            .iter()
            .enumerate()
            .map(|(index, gauge)| self.card(index, gauge, p, clock));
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
                .title(metric_panel_title(gauge.kind.title(estimate), Some("%")))
                .width(Length::Fill)
                .view(p)
        });
        column![
            text(if estimate { WINDOWS_CAPTION } else { CAPTION })
                .size(12)
                .color(p.text_secondary),
            Row::with_children(cards).spacing(16),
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

    fn history(metric: ResourceMetric, points: &[(i64, f64)]) -> SeriesHistory {
        SeriesHistory {
            key: SeriesKey::new(metric, None),
            points: points
                .iter()
                .map(|&(ts_unix_ms, value)| SeriesPoint { ts_unix_ms, value })
                .collect(),
        }
    }

    fn windows_estimate() -> PressureStats {
        let some = |v: f64| PressureResource {
            some: Some(PressureWindows {
                avg10: v,
                avg60: v,
                avg300: v,
            }),
            ..PressureResource::default()
        };
        PressureStats {
            cpu_some_avg10: 40.0,
            memory_some_avg10: 0.0,
            io_some_avg10: 0.0,
            detail: Some(PressureDetail {
                source: PressureSource::WindowsEstimate,
                cpu: some(40.0),
                memory: PressureResource::default(),
                io: some(0.0),
                windows: Some(WindowsPressureFacts {
                    processor_queue_length: Some(3.0),
                    logical_cpus: 8,
                    page_reads_per_sec: Some(50.0),
                    disk_read_latency_ms: Some(4.0),
                    busiest_disk: Some("0 C:".into()),
                    busiest_disk_busy_pct: Some(12.0),
                    ..WindowsPressureFacts::default()
                }),
            }),
        }
    }

    #[test]
    fn the_info_button_toggles_the_explanation_of_its_card() {
        let mut state = State::new();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        let client = ResourcesClient::new(ctx.host.clone());
        assert!(state.gauges.iter().all(|g| !g.explanation_shown));
        let _ = state.update(Message::ToggleExplanation(1), &client, &clock());
        assert!(!state.gauges[0].explanation_shown);
        assert!(state.gauges[1].explanation_shown);
        let _ = state.update(Message::ToggleExplanation(1), &client, &clock());
        assert!(!state.gauges[1].explanation_shown);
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
                detail: None,
            }),
            &c,
        );
        assert_eq!(state.gauges[0].bar.target(), 0.25);
        assert_eq!(state.gauges[2].bar.target(), 1.0);
        assert_eq!(state.gauges[1].value, Some(0.0));
        assert_eq!(state.source, PressureSource::LinuxSystem);
    }

    #[test]
    fn a_resource_without_a_measurement_reads_unknown() {
        let mut state = State::new();
        state.observe(Some(&windows_estimate()), &clock());
        assert_eq!(state.gauges[0].value, Some(40.0));
        assert_eq!(state.gauges[1].value, None);
        assert_eq!(state.gauges[2].value, Some(0.0));
        assert!(state.estimate());
    }

    #[test]
    fn explanations_differ_for_every_source_and_resource() {
        let sources = [
            PressureSource::LinuxSystem,
            PressureSource::LinuxCgroup,
            PressureSource::WindowsEstimate,
        ];
        let mut seen = Vec::new();
        for source in sources {
            for resource in Waiting::ALL {
                let text = PressureExplanation::text(source, resource);
                assert!(!seen.contains(&text));
                seen.push(text);
                if source == PressureSource::WindowsEstimate {
                    assert!(text.contains("stimate"));
                }
            }
        }
        assert!(
            PressureExplanation::text(PressureSource::LinuxCgroup, Waiting::Cpu)
                .contains("container or service group")
        );
    }

    #[test]
    fn windows_titles_are_estimates() {
        assert_eq!(Waiting::Cpu.title(true), "CPU waiting (estimate)");
        assert_eq!(Waiting::Cpu.title(false), "CPU waiting");
        assert_eq!(Waiting::Disk.title(true), "Disk waiting (estimate)");
    }

    #[test]
    fn windows_facts_fill_the_cards() {
        let stats = windows_estimate();
        let facts = stats.detail.unwrap().windows.unwrap();
        let cpu = facts_rows(Waiting::Cpu, &facts);
        assert_eq!(cpu[0].1, "3.0 (8 processors)");
        let memory = facts_rows(Waiting::Memory, &facts);
        assert_eq!(memory[0].1, "50.0/s at 4.0 ms");
        let disk = facts_rows(Waiting::Disk, &facts);
        assert_eq!(disk[0].1, "0 C:, 12.0% busy");
    }

    #[test]
    fn unavailable_reason_is_kept_for_the_empty_state() {
        let mut state = State::new();
        state.set_availability(false, Some("needs PSI"));
        assert_eq!(
            state.availability,
            Availability::Unavailable(Some("needs PSI".into()))
        );
        state.set_availability(true, None);
        assert_eq!(state.availability, Availability::Available);
    }

    #[test]
    fn stale_history_replies_are_ignored() {
        let mut state = State::new();
        let c = clock();
        state.generation = 2;
        let reply = history(ResourceMetric::PressureCpuSomeAvg10, &[(1, 3.0)]);
        state.gauges[0].history = History::Loading;
        state.apply(1, 0, false, Ok(reply.clone()), &c);
        assert_eq!(state.gauges[0].history, History::Loading);

        state.apply(2, 0, false, Ok(reply), &c);
        assert_eq!(state.gauges[0].history, History::Ready);
    }

    #[test]
    fn memory_chart_waits_for_both_series() {
        let mut state = State::new();
        let c = clock();
        state.generation = 1;
        assert_eq!(state.gauges[1].wanted, [true, true]);
        assert_eq!(
            Waiting::Memory.full_metric(),
            Some(ResourceMetric::PressureMemoryFullAvg10)
        );
        state.apply(
            1,
            1,
            false,
            Ok(history(
                ResourceMetric::PressureMemorySomeAvg10,
                &[(1, 3.0)],
            )),
            &c,
        );
        assert_eq!(state.gauges[1].history, History::Loading);
        state.apply(
            1,
            1,
            true,
            Ok(history(
                ResourceMetric::PressureMemoryFullAvg10,
                &[(1, 1.0)],
            )),
            &c,
        );
        assert_eq!(state.gauges[1].history, History::Ready);
    }

    #[test]
    fn failed_history_shows_the_reason() {
        let mut state = State::new();
        state.generation = 1;
        state.apply(1, 1, false, Err(Failure::NotConnected), &clock());
        state.apply(1, 1, true, Err(Failure::NotConnected), &clock());
        assert_eq!(
            state.gauges[1].history,
            History::Unavailable(Failure::NotConnected.message())
        );
    }
}
