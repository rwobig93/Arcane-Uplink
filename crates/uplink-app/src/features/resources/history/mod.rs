//! History tab: one eased chart per stored series, grouped into collapsible sections that share
//! a range picker. Brushing a chart zooms every chart to the chosen window and reloads it.
//!
//! Charts only load while their section is open and the tab is on screen.

mod combined;
mod groups;
mod layout;
mod placement;
mod process_chart;

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use iced::widget::{column, row, space, text};
use iced::{Element, Length, Task};
use uplink_proto::query::{TimeRange, UnixMs};
use uplink_proto::resources::{
    Command, ProcessHistory, ReadCommand, Response, SeriesDescriptor, SeriesHistory, PILLAR,
};

use self::combined::{reconcile, ChartGroup, Status};
use self::groups::{group_series, GroupId, NO_TEMPERATURE_SENSORS_NOTE};
use self::layout::{section_state_key, GroupSections, Layout, Section};
use self::placement::{arrange, Companion, Slot};
use self::process_chart::{Body, GpuView, ProcessUsageChart};
use super::live::client::{Failure, ResourcesClient};
use super::live::labels::estimate_metric_label;
use crate::config::{NetworkRateUnit, UiConfig};
use crate::kit::chart::{ChartId, HoverSync, PointCountOptions};
use crate::kit::disclosure::Disclosure;
use crate::kit::empty_state::EmptyState;
use crate::kit::form::small_button;
use crate::kit::panel::Panel;
use crate::kit::range_picker::{RangePicker, TimeRangePreset};
use crate::kit::scroll::ScrollPage;
use crate::kit::search_field::SearchField;
use crate::motion::{Animate, MotionClock};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::{ButtonKind, Palette};
use uplink_core::time::now_unix_ms;

/// Pixel width history requests are sized for: roughly half the screen, two charts per row.
const ASSUMED_CHART_WIDTH_PX: f32 = 600.0;
const CHART_HEIGHT: f32 = 120.0;
const CHARTS_PER_ROW: usize = 2;
const DEFAULT_RANGE: TimeRangePreset = TimeRangePreset::OneHour;
/// Quiet time after the last keystroke before the filter is applied.
const FILTER_DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone)]
pub enum Message {
    Range(TimeRangePreset),
    Brush(TimeRange),
    SeriesLoaded(Result<Vec<SeriesDescriptor>, Failure>),
    Loaded {
        generation: u64,
        chart: usize,
        /// Which of the chart's series the reply is for.
        member: usize,
        result: Result<SeriesHistory, Failure>,
    },
    /// Opens or closes a section; the flag is its default state.
    Toggle(&'static str, bool),
    /// Opens or closes every section.
    SetAll(bool),
    Legend {
        chart: usize,
        index: usize,
    },
    /// Shows or hides every series of a combined chart.
    LegendAll {
        chart: usize,
        hidden: bool,
    },
    /// Raw search text as typed; applied once typing pauses.
    Filter(String),
    /// A keystroke's debounce timer elapsed; ignored when a newer keystroke superseded it.
    FilterSettled(u64),
    /// A reply to a per-app chart request.
    AppsLoaded {
        generation: u64,
        companion: Companion,
        result: Result<ProcessHistory, Failure>,
    },
    /// Shows or hides one series of a per-app chart.
    AppsLegend {
        companion: Companion,
        index: usize,
    },
    /// Switches what the GPU per-app chart plots.
    AppsView(GpuView),
    /// The pointer moved over a chart (`Some`) or left it; linked charts follow.
    Hover {
        chart: ChartId,
        ts: Option<UnixMs>,
    },
}

/// Tags each keystroke so only the timer of the latest one applies the filter.
#[derive(Debug, Default)]
struct FilterDebounce {
    generation: u64,
}

impl FilterDebounce {
    /// Registers a keystroke and returns the tag its timer must carry.
    fn bump(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}

/// The time window the charts show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    Preset(TimeRangePreset),
    /// A brushed window; no preset reads as active.
    Custom(TimeRange),
}

impl Span {
    fn window(self, now_ms: i64) -> TimeRange {
        match self {
            Self::Preset(preset) => preset.window_ending_at(now_ms),
            Self::Custom(window) => window,
        }
    }

    fn preset(self) -> Option<TimeRangePreset> {
        match self {
            Self::Preset(preset) => Some(preset),
            Self::Custom(_) => None,
        }
    }

    /// Smallest preset whose range covers the window; its rollup tier bounds the point count.
    fn tier(self) -> TimeRangePreset {
        match self {
            Self::Preset(preset) => preset,
            Self::Custom(window) => {
                let span = window.end_unix_ms - window.start_unix_ms;
                TimeRangePreset::ALL
                    .iter()
                    .copied()
                    .find(|p| p.duration_ms() >= span)
                    .unwrap_or(TimeRangePreset::OneYear)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SeriesList {
    Loading,
    Ready,
    Unavailable(String),
    Failed(String),
}

pub struct State {
    client: ResourcesClient,
    visible: bool,
    span: Span,
    /// Window of the current load generation.
    window: TimeRange,
    rate: NetworkRateUnit,
    series: SeriesList,
    layout: Layout,
    charts: Vec<ChartGroup>,
    generation: u64,
    /// Search text as typed, shown in the field.
    filter_input: String,
    /// Search text the charts are filtered by.
    filter: String,
    debounce: FilterDebounce,
    /// Chart series first requested because the filter revealed them; their data snaps in.
    snap_on_load: HashSet<(usize, usize)>,
    /// Per-app charts, indexed by [`Companion::index`].
    companions: Vec<ProcessUsageChart>,
    /// The system chart each per-app chart sits beside, once the series are known.
    anchors: [Option<usize>; Companion::ALL.len()],
    /// Hover time shared by every chart on the tab.
    hover: HoverSync,
    /// Whether the agent's waiting values are estimates, which the series names say.
    pressure_estimate: bool,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("visible", &self.visible)
            .field("series", &self.series)
            .field("charts", &self.charts.len())
            .finish_non_exhaustive()
    }
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: ResourcesClient::new(ctx.host.clone()),
            visible: false,
            span: Span::Preset(DEFAULT_RANGE),
            window: TimeRange::new(0, 0),
            rate: ctx.ui.network_rate_unit,
            series: SeriesList::Loading,
            layout: Layout::default(),
            charts: Vec::new(),
            generation: 0,
            filter_input: String::new(),
            filter: String::new(),
            debounce: FilterDebounce::default(),
            snap_on_load: HashSet::new(),
            companions: Companion::ALL
                .into_iter()
                .map(ProcessUsageChart::new)
                .collect(),
            anchors: [None; Companion::ALL.len()],
            hover: HoverSync::new(),
            pressure_estimate: false,
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        self.rate = ctx.ui.network_rate_unit;
        match message {
            Message::Range(preset) => {
                self.span = Span::Preset(preset);
                self.reload()
            }
            Message::Brush(window) => {
                self.span = Span::Custom(window);
                for chart in &mut self.charts {
                    chart.chart_mut().set_window(Some(window), &ctx.clock);
                }
                for chart in &mut self.companions {
                    chart.chart_mut().set_window(Some(window), &ctx.clock);
                }
                self.reload()
            }
            Message::SeriesLoaded(Ok(descriptors)) => {
                self.set_series(descriptors, &ctx.ui);
                self.series = SeriesList::Ready;
                self.reload()
            }
            Message::SeriesLoaded(Err(failure)) => {
                self.series = if failure.is_unavailable() {
                    SeriesList::Unavailable(failure.message())
                } else {
                    SeriesList::Failed(failure.message())
                };
                Task::none()
            }
            Message::Loaded {
                generation,
                chart,
                member,
                result,
            } => {
                let snap = self.snap_on_load.remove(&(chart, member));
                if let Some(chart) = self.charts.get_mut(chart) {
                    if snap {
                        let still = MotionClock::new(ctx.clock.now(), true);
                        chart.apply(generation, member, result, self.window, self.rate, &still);
                    } else {
                        chart.apply(
                            generation,
                            member,
                            result,
                            self.window,
                            self.rate,
                            &ctx.clock,
                        );
                    }
                }
                Task::none()
            }
            Message::Toggle(key, default_open) => {
                let open = self.layout.toggle(key, default_open);
                ctx.set_ui_state(&section_state_key(key), open, default_open);
                self.load_open()
            }
            Message::SetAll(open) => {
                for (key, default_open) in self.layout.set_all(open) {
                    ctx.set_ui_state(&section_state_key(key), open, default_open);
                }
                self.load_open()
            }
            Message::Legend { chart, index } => {
                if let Some(chart) = self.charts.get_mut(chart) {
                    chart.chart_mut().toggle_series(index, &ctx.clock);
                }
                Task::none()
            }
            Message::LegendAll { chart, hidden } => {
                if let Some(chart) = self.charts.get_mut(chart) {
                    chart.chart_mut().set_all_hidden(hidden, &ctx.clock);
                }
                Task::none()
            }
            Message::AppsLoaded {
                generation,
                companion,
                result,
            } => {
                if let Some(chart) = self.companions.get_mut(companion.index()) {
                    chart.apply(generation, result, self.window, &ctx.clock);
                }
                self.link_companion_search();
                Task::none()
            }
            Message::AppsLegend { companion, index } => {
                if let Some(chart) = self.companions.get_mut(companion.index()) {
                    chart.chart_mut().toggle_series(index, &ctx.clock);
                }
                Task::none()
            }
            Message::AppsView(view) => {
                let changed = self
                    .companions
                    .get_mut(Companion::Gpu.index())
                    .is_some_and(|chart| chart.set_gpu_view(view));
                self.link_companion_search();
                if changed {
                    self.load_open()
                } else {
                    Task::none()
                }
            }
            Message::Hover { chart, ts } => {
                if self.hover.update(chart, ts) {
                    self.apply_guides();
                }
                Task::none()
            }
            Message::Filter(query) => {
                self.filter_input = query;
                let generation = self.debounce.bump();
                Task::perform(tokio::time::sleep(FILTER_DEBOUNCE), move |()| {
                    Message::FilterSettled(generation)
                })
            }
            Message::FilterSettled(generation) => {
                if !self.debounce.is_current(generation) || self.filter == self.filter_input {
                    return Task::none();
                }
                self.filter = self.filter_input.clone();
                self.request_open(true)
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        match &self.series {
            SeriesList::Unavailable(reason) | SeriesList::Failed(reason) => {
                return EmptyState::new("History unavailable")
                    .description(reason.as_str())
                    .view(p);
            }
            SeriesList::Loading | SeriesList::Ready => {}
        }

        let picker =
            RangePicker::new(TimeRangePreset::ALL, self.span.preset(), p, Message::Range).view();
        let picker = row![
            picker,
            space().width(Length::Fill),
            small_button(
                p,
                "Expand all",
                ButtonKind::Ghost,
                Some(Message::SetAll(true))
            ),
            small_button(
                p,
                "Collapse all",
                ButtonKind::Ghost,
                Some(Message::SetAll(false))
            ),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);
        let search = SearchField::new("Filter charts", &self.filter_input, Message::Filter).view(p);
        let groups = self.visible_groups();
        let force = self.filtering();
        let body: Element<'a, Message> = if self.series == SeriesList::Loading {
            EmptyState::new("Loading available metrics...").view(p)
        } else if self.layout.is_empty() {
            EmptyState::new("No metrics reported yet").view(p)
        } else if groups.is_empty() {
            EmptyState::new("No matches")
                .description("No chart matches the filter.")
                .view(p)
        } else {
            let sensors_key = GroupId::Sensors.key();
            let missing_sensors = !force && !groups.iter().any(|g| g.section.key == sensors_key);
            let mut sections = groups
                .iter()
                .filter(|group| !self.group_is_empty(group, force))
                .map(|group| {
                    let mut content = column![].spacing(12);
                    if force || self.layout.is_open(&group.section) {
                        if !group.section.series.is_empty() {
                            content = content.push(self.grid(&group.section, ctx));
                        }
                        if let Some(nested) = group
                            .nested
                            .as_ref()
                            .filter(|n| !self.section_is_empty(n, force))
                        {
                            content = content.push(self.section(nested, force, ctx));
                        }
                    }
                    self.disclosure(&group.section, content.into(), force, p)
                })
                .collect::<Vec<_>>();
            if missing_sensors {
                let section = Section {
                    key: sensors_key,
                    title: GroupId::Sensors.title(),
                    default_open: true,
                    series: Vec::new(),
                };
                let note = text(NO_TEMPERATURE_SENSORS_NOTE)
                    .size(13)
                    .color(p.text_muted);
                let content = if self.layout.is_open(&section) {
                    note.into()
                } else {
                    space().into()
                };
                sections.push(self.disclosure(&section, content, false, p));
            }
            ScrollPage::new(column(sections).spacing(12)).view(p)
        };
        column![picker, search, body]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// Tells the tab whether it is on screen; showing it (re)loads the series list.
    pub fn set_visible(&mut self, visible: bool) -> Task<Message> {
        if self.visible == visible {
            return Task::none();
        }
        self.visible = visible;
        self.filter.clear();
        self.filter_input.clear();
        self.debounce.bump();
        self.snap_on_load.clear();
        if visible {
            Task::perform(fetch_series(self.client.clone()), Message::SeriesLoaded)
        } else {
            Task::none()
        }
    }

    /// Whether a frame subscription is needed to keep the tab's animations moving.
    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.visible
            && (self.charts.iter().any(|c| c.is_animating(clock))
                || self.companions.iter().any(|c| c.is_animating(clock)))
    }

    /// Names the waiting charts as estimates or not, as the live agent reports.
    pub fn set_pressure_estimate(&mut self, estimate: bool) {
        if self.pressure_estimate != estimate {
            self.pressure_estimate = estimate;
            self.apply_pressure_estimate();
        }
    }

    fn apply_pressure_estimate(&mut self) {
        let estimate = self.pressure_estimate;
        for chart in &mut self.charts {
            if estimate_metric_label(chart.metric()).is_some() {
                chart.set_estimate(estimate);
            }
        }
    }

    /// Rebuilds the charts for a new series list, keeping the ones whose series is still there.
    fn set_series(&mut self, descriptors: Vec<SeriesDescriptor>, ui: &UiConfig) {
        let specs = self
            .layout
            .replace(&group_series(&descriptors), |key| ui.ui_state::<bool>(key));
        self.charts = reconcile(&specs, std::mem::take(&mut self.charts));
        self.apply_pressure_estimate();
        self.anchors = self.find_anchors();
        self.link_companion_search();
    }

    /// The system chart each per-app chart sits beside, whatever the filter.
    fn find_anchors(&self) -> [Option<usize>; Companion::ALL.len()] {
        let mut anchors = [None; Companion::ALL.len()];
        for group in self.layout.matching("", |_| "") {
            for section in std::iter::once(&group.section).chain(group.nested.as_ref()) {
                let found = Companion::in_section(section.key, &section.series, |i| {
                    self.charts.get(i).map(ChartGroup::metric)
                });
                if let Some((companion, anchor)) = found {
                    anchors[companion.index()] = Some(anchor);
                }
            }
        }
        anchors
    }

    /// Hands each per-app chart's search text to its system chart, so the filter keeps the pair
    /// together whichever of the two it matches.
    fn link_companion_search(&mut self) {
        for (companion, anchor) in self.companions.iter().zip(self.anchors) {
            if let Some(chart) = anchor.and_then(|i| self.charts.get_mut(i)) {
                chart.set_companion_search(companion.search_text());
            }
        }
    }

    /// Gives every chart the time another chart is hovered at, and clears it when the pointer
    /// leaves.
    fn apply_guides(&mut self) {
        for (index, chart) in self.charts.iter_mut().enumerate() {
            let guide = self.hover.guide_for(system_chart_id(index));
            chart.chart_mut().set_guide(guide);
        }
        for chart in &mut self.companions {
            let guide = self.hover.guide_for(companion_chart_id(chart.companion()));
            chart.chart_mut().set_guide(guide);
        }
    }

    /// Per-app charts whose section is open and still shown by the filter.
    fn open_companions(&self) -> Vec<Companion> {
        let force = self.filtering();
        let mut open = Vec::new();
        for group in self.visible_groups() {
            if !(force || self.layout.is_open(&group.section)) {
                continue;
            }
            let nested = group
                .nested
                .as_ref()
                .filter(|n| force || self.layout.is_open(n));
            for section in std::iter::once(&group.section).chain(nested) {
                let found = Companion::in_section(section.key, &section.series, |i| {
                    self.charts.get(i).map(ChartGroup::metric)
                });
                open.extend(found.map(|(companion, _)| companion));
            }
        }
        open
    }

    fn filtering(&self) -> bool {
        !self.filter.trim().is_empty()
    }

    /// The sections and charts left by the filter; every one counts as open while it is set.
    fn visible_groups(&self) -> Vec<GroupSections> {
        self.layout.matching(&self.filter, |i| {
            self.charts.get(i).map_or("", ChartGroup::search_text)
        })
    }

    /// Starts a new load generation over the current span.
    fn reload(&mut self) -> Task<Message> {
        self.generation += 1;
        let now = now_unix_ms();
        self.window = self.span.window(now);
        self.load_open()
    }

    /// Requests every chart in an open section that has not been asked for in this generation.
    fn load_open(&mut self) -> Task<Message> {
        self.request_open(false)
    }

    /// Requests the open charts; with `snap`, their replies are shown without easing.
    fn request_open(&mut self, snap: bool) -> Task<Message> {
        let generation = self.generation;
        let points = self
            .span
            .tier()
            .point_count(ASSUMED_CHART_WIDTH_PX, &PointCountOptions::default());
        let mut tasks = Vec::new();
        for index in self
            .layout
            .open_charts_in(&self.visible_groups(), self.filtering())
        {
            let Some(chart) = self.charts.get_mut(index) else {
                continue;
            };
            for member in 0..chart.member_count() {
                if !chart.needs_load(generation, member) {
                    continue;
                }
                let Some(key) = chart.member_key(member).cloned() else {
                    continue;
                };
                chart.begin_load(generation, member);
                if snap {
                    self.snap_on_load.insert((index, member));
                } else {
                    self.snap_on_load.remove(&(index, member));
                }
                tasks.push(Task::perform(
                    self.client.clone().history(key, self.window, points),
                    move |result| Message::Loaded {
                        generation,
                        chart: index,
                        member,
                        result,
                    },
                ));
            }
        }
        for companion in self.open_companions() {
            let Some(chart) = self.companions.get_mut(companion.index()) else {
                continue;
            };
            if !chart.needs_load(generation) {
                continue;
            }
            chart.begin_load(generation);
            let query = chart.query(self.window, ASSUMED_CHART_WIDTH_PX);
            tasks.push(Task::perform(
                self.client.clone().process_history(query),
                move |result| Message::AppsLoaded {
                    generation,
                    companion,
                    result,
                },
            ));
        }
        Task::batch(tasks)
    }

    /// Whether a chart has loaded for the current range and holds no points.
    fn chart_is_empty(&self, index: usize) -> bool {
        self.charts
            .get(index)
            .is_some_and(|c| is_empty_chart(&c.status(), c.has_points()))
    }

    /// Whether an opened section has charts and every one of them loaded empty.
    fn section_is_empty(&self, section: &Section, force: bool) -> bool {
        (force || self.layout.is_open(section))
            && all_empty(section.series.iter().map(|&i| self.chart_is_empty(i)))
    }

    /// Whether a group's charts, nested ones included, have all loaded empty.
    fn group_is_empty(&self, group: &GroupSections, force: bool) -> bool {
        let top = &group.section;
        let top_open = force || self.layout.is_open(top);
        let nested_open = group
            .nested
            .as_ref()
            .is_some_and(|n| force || self.layout.is_open(n));
        let charts = top
            .series
            .iter()
            .chain(group.nested.iter().flat_map(|n| &n.series));
        top_open
            && (group.nested.is_none() || nested_open)
            && all_empty(charts.map(|&i| self.chart_is_empty(i)))
    }

    fn disclosure<'a>(
        &self,
        section: &Section,
        content: Element<'a, Message>,
        force: bool,
        p: Palette,
    ) -> Element<'a, Message> {
        Disclosure::new(
            section.title,
            force || self.layout.is_open(section),
            Message::Toggle(section.key, section.default_open),
            content,
        )
        .view(p)
    }

    /// A nested section: its own disclosure around a chart grid.
    fn section<'a>(
        &'a self,
        section: &Section,
        force: bool,
        ctx: &ViewCtx,
    ) -> Element<'a, Message> {
        let content = if force || self.layout.is_open(section) {
            self.grid(section, ctx)
        } else {
            space().into()
        };
        self.disclosure(section, content, force, ctx.palette)
    }

    fn grid<'a>(&'a self, section: &Section, ctx: &ViewCtx) -> Element<'a, Message> {
        let shown: Vec<usize> = section
            .series
            .iter()
            .copied()
            .filter(|&i| !self.chart_is_empty(i))
            .collect();
        let slots = arrange(section.key, &shown, |i| {
            self.charts.get(i).map(ChartGroup::metric)
        });
        let rows = slots.chunks(CHARTS_PER_ROW).map(|cells| {
            let mut line = row![].spacing(12);
            for &cell in cells {
                line = line.push(match cell {
                    Slot::Chart(index) => self.panel(index, ctx),
                    Slot::Apps(companion) => self.apps_panel(companion, ctx),
                });
            }
            for _ in cells.len()..CHARTS_PER_ROW {
                line = line.push(space().width(Length::FillPortion(1)));
            }
            Element::from(line)
        });
        column(rows).spacing(12).into()
    }

    fn apps_panel<'a>(&'a self, companion: Companion, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let Some(usage) = self.companions.get(companion.index()) else {
            return space().into();
        };
        let muted = |label: String| text(label).size(13).color(p.text_muted).into();
        let body: Element<'a, Message> = match usage.body() {
            Body::Chart => {
                let id = companion_chart_id(companion);
                let mut content = column![
                    Element::from(
                        usage
                            .chart()
                            .view(ctx.clock, &p)
                            .height(CHART_HEIGHT)
                            .wheel_zoom(false)
                            .on_select(Message::Brush)
                            .on_hover(move |ts| Message::Hover { chart: id, ts })
                    ),
                    usage.legend(p, move |index| Message::AppsLegend { companion, index }),
                ]
                .spacing(6);
                if let Some(note) = usage.note() {
                    content = content.push(text(note).size(12).color(p.text_muted));
                }
                content.into()
            }
            Body::Loading => muted("Loading...".to_owned()),
            Body::Message(message) => muted(message),
        };
        let body = if companion == Companion::Gpu {
            let toggle = row(GpuView::ALL.map(|view| {
                let kind = if usage.gpu_view() == view {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Ghost
                };
                small_button(p, view.label(), kind, Some(Message::AppsView(view)))
            }))
            .spacing(4);
            column![toggle, body].spacing(8).into()
        } else {
            body
        };
        Panel::new(body)
            .title(usage.title())
            .width(Length::FillPortion(1))
            .view(p)
    }

    fn panel<'a>(&'a self, index: usize, ctx: &ViewCtx) -> Element<'a, Message> {
        let p = ctx.palette;
        let Some(metric) = self.charts.get(index) else {
            return space().into();
        };
        let muted = |label: &'a str| text(label).size(13).color(p.text_muted).into();
        let status = metric.status();
        let body: Element<'a, Message> = match status {
            Status::Ready if metric.has_points() => {
                let toggle = move |series| Message::Legend {
                    chart: index,
                    index: series,
                };
                let legend = if metric.is_combined() {
                    metric.chart().legend_with_bulk(
                        p,
                        toggle,
                        Message::LegendAll {
                            chart: index,
                            hidden: false,
                        },
                        Message::LegendAll {
                            chart: index,
                            hidden: true,
                        },
                    )
                } else {
                    metric.chart().legend(p, toggle)
                };
                column![
                    Element::from(
                        metric
                            .chart()
                            .view(ctx.clock, &p)
                            .height(CHART_HEIGHT)
                            .wheel_zoom(false)
                            .on_select(Message::Brush)
                            .on_hover(move |ts| Message::Hover {
                                chart: system_chart_id(index),
                                ts,
                            })
                    ),
                    legend,
                ]
                .spacing(6)
                .into()
            }
            Status::Ready => muted("No data"),
            Status::Loading => muted("Loading..."),
            Status::Unavailable(reason) => text(reason).size(13).color(p.text_muted).into(),
            Status::Failed => muted("History unavailable"),
        };
        Panel::new(body)
            .title(metric.panel_title())
            .width(Length::FillPortion(1))
            .view(p)
    }
}

/// Ids of per-app charts start here, clear of any system chart index.
const COMPANION_ID_BASE: u32 = 1 << 16;

fn system_chart_id(index: usize) -> ChartId {
    ChartId(index as u32)
}

fn companion_chart_id(companion: Companion) -> ChartId {
    ChartId(COMPANION_ID_BASE + companion.index() as u32)
}

/// A chart is hidden once its replies are in and none carries a point; until then it stays.
fn is_empty_chart(status: &Status, has_points: bool) -> bool {
    matches!(status, Status::Ready) && !has_points
}

/// True for a non-empty run of flags that are all set.
fn all_empty(flags: impl Iterator<Item = bool>) -> bool {
    let mut any = false;
    for flag in flags {
        if !flag {
            return false;
        }
        any = true;
    }
    any
}

async fn fetch_series(client: ResourcesClient) -> Result<Vec<SeriesDescriptor>, Failure> {
    match client.call(Command::Read(ReadCommand::ListSeries)).await? {
        Response::Series(series) => Ok(series),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use uplink_proto::query::SeriesPoint;
    use uplink_proto::resources::{ResourceMetric, SeriesKey};

    use crate::shell::ctx::AppCtx;

    use super::combined::ChartSpec;
    use super::*;

    #[test]
    fn keystrokes_inside_the_window_leave_one_current_generation() {
        let mut debounce = FilterDebounce::default();
        let tags: Vec<u64> = (0..5).map(|_| debounce.bump()).collect();
        let applied = tags.iter().filter(|g| debounce.is_current(**g)).count();
        assert_eq!(applied, 1);
        assert!(debounce.is_current(*tags.last().unwrap()));
    }

    #[test]
    fn loading_charts_stay_and_ready_empty_ones_hide() {
        assert!(!is_empty_chart(&Status::Loading, false));
        assert!(!is_empty_chart(&Status::Failed, false));
        assert!(!is_empty_chart(&Status::Ready, true));
        assert!(is_empty_chart(&Status::Ready, false));
    }

    #[test]
    fn a_section_hides_only_when_every_chart_is_empty() {
        assert!(!all_empty(std::iter::empty()));
        assert!(!all_empty([true, false].into_iter()));
        assert!(!all_empty([false, false].into_iter()));
        assert!(all_empty([true, true].into_iter()));
    }

    #[test]
    fn stale_generation_is_ignored() {
        let mut debounce = FilterDebounce::default();
        let first = debounce.bump();
        let second = debounce.bump();
        assert!(!debounce.is_current(first));
        assert!(debounce.is_current(second));
    }

    #[test]
    fn data_for_a_revealed_chart_applies_without_easing() {
        let descriptor = SeriesDescriptor {
            key: SeriesKey::new(ResourceMetric::CpuTotalPct, None),
            unit: "%".into(),
        };
        let history = |value: f64| SeriesHistory {
            key: descriptor.key.clone(),
            points: (0..3)
                .map(|i| SeriesPoint {
                    ts_unix_ms: i * 1000,
                    value,
                })
                .collect(),
        };
        let window = TimeRange::new(0, 3000);
        let rate = NetworkRateUnit::default();
        let mut chart = ChartGroup::new(&ChartSpec::single(descriptor.clone()));
        let live = MotionClock::new(Instant::now(), false);
        chart.begin_load(1, 0);
        chart.apply(1, 0, Ok(history(10.0)), window, rate, &live);
        chart.begin_load(2, 0);
        let still = MotionClock::new(Instant::now(), true);
        chart.apply(2, 0, Ok(history(90.0)), window, rate, &still);
        assert!(!chart.is_animating(&still));
    }

    #[test]
    fn preset_span_reports_its_preset_and_window() {
        let span = Span::Preset(TimeRangePreset::OneHour);
        assert_eq!(span.preset(), Some(TimeRangePreset::OneHour));
        assert_eq!(span.window(5_000_000), TimeRange::new(1_400_000, 5_000_000));
    }

    #[test]
    fn brushed_span_has_no_active_preset_and_keeps_its_window() {
        let window = TimeRange::new(10, 20);
        let span = Span::Custom(window);
        assert_eq!(span.preset(), None);
        assert_eq!(span.window(99), window);
    }

    #[test]
    fn brushed_span_uses_the_smallest_covering_tier() {
        let minute = 60_000;
        assert_eq!(
            Span::Custom(TimeRange::new(0, 2 * minute)).tier(),
            TimeRangePreset::FiveMinutes
        );
        assert_eq!(
            Span::Custom(TimeRange::new(0, 90 * minute)).tier(),
            TimeRangePreset::OneDay
        );
        assert_eq!(
            Span::Custom(TimeRange::new(0, 4000 * 24 * 60 * minute)).tier(),
            TimeRangePreset::OneYear
        );
    }

    fn descriptor(metric: ResourceMetric, instance: Option<&str>) -> SeriesDescriptor {
        SeriesDescriptor {
            key: SeriesKey::new(metric, instance.map(str::to_owned)),
            unit: "%".into(),
        }
    }

    /// A tab with cores, memory, swap and one disk's series loaded into its layout.
    fn state_with_series() -> (tokio::runtime::Runtime, AppCtx, State) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.set_series(
            vec![
                descriptor(ResourceMetric::CpuTotalPct, None),
                descriptor(ResourceMetric::CpuCorePct, Some("0")),
                descriptor(ResourceMetric::CpuCorePct, Some("1")),
                descriptor(ResourceMetric::MemoryUsedBytes, None),
                descriptor(ResourceMetric::SwapUsedBytes, None),
                descriptor(ResourceMetric::DiskUsedBytes, Some("C:")),
                descriptor(ResourceMetric::DiskBusyPct, Some("C:")),
            ],
            &ctx.ui,
        );
        (runtime, ctx, state)
    }

    fn app_reply(label: &str) -> ProcessHistory {
        ProcessHistory {
            metric: uplink_proto::resources::UsageMetric::Cpu,
            bucket_ms: 10_000,
            buckets: vec![0, 10_000],
            apps: vec![uplink_proto::resources::ProcessHistoryApp {
                key: label.to_lowercase(),
                label: label.to_owned(),
                kind: "app".into(),
                exe_path: None,
                service: None,
                average: 1.0,
                peak: 2.0,
                values: vec![Some(1.0), Some(2.0)],
            }],
            other: vec![None, None],
            total: vec![Some(1.0), Some(2.0)],
            io_scope: uplink_proto::resources::ProcessIoScope::Disk,
            recording: true,
        }
    }

    #[test]
    fn each_per_app_chart_finds_its_system_chart() {
        let (_rt, _ctx, state) = state_with_series();
        let metric = |companion: Companion| {
            state.anchors[companion.index()]
                .and_then(|i| state.charts.get(i))
                .map(ChartGroup::metric)
        };
        assert_eq!(metric(Companion::Cpu), Some(ResourceMetric::CpuCorePct));
        assert_eq!(
            metric(Companion::Memory),
            Some(ResourceMetric::MemoryUsedBytes)
        );
        assert_eq!(metric(Companion::Disk), Some(ResourceMetric::DiskBusyPct));
    }

    #[test]
    fn network_by_app_sits_beside_the_network_chart_and_asks_for_the_network_metric() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.set_series(
            vec![
                descriptor(ResourceMetric::NetRxBps, Some("eth0")),
                descriptor(ResourceMetric::NetTxBps, Some("eth0")),
            ],
            &ctx.ui,
        );
        let anchor = state.anchors[Companion::Network.index()].expect("network anchor");
        assert_eq!(state.charts[anchor].metric(), ResourceMetric::NetRxBps);
        assert!(state.open_companions().contains(&Companion::Network));
        assert_eq!(
            state.companions[Companion::Network.index()]
                .query(TimeRange::new(0, 60_000), 600.0)
                .metric,
            uplink_proto::resources::UsageMetric::Network
        );
    }

    #[test]
    fn gpu_by_app_sits_beside_the_utilisation_chart_and_the_toggle_requests_memory() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let mut state = State::new(&ctx);
        state.set_series(
            vec![
                descriptor(ResourceMetric::GpuMemoryUsedBytes, Some("0")),
                descriptor(ResourceMetric::GpuUtilPct, Some("0")),
            ],
            &ctx.ui,
        );
        let anchor = state.anchors[Companion::Gpu.index()].expect("gpu anchor");
        assert_eq!(state.charts[anchor].metric(), ResourceMetric::GpuUtilPct);
        assert!(state.open_companions().contains(&Companion::Gpu));
        let gpu = Companion::Gpu.index();
        let window = TimeRange::new(0, 60_000);
        assert_eq!(
            state.companions[gpu].query(window, 600.0).metric,
            uplink_proto::resources::UsageMetric::Gpu
        );

        state.companions[gpu].begin_load(1);
        state.generation = 2;
        assert!(state.companions[gpu].needs_load(2));
        let _ = state.update(Message::AppsView(GpuView::Memory), &mut ctx);
        assert_eq!(
            state.companions[gpu].query(window, 600.0).metric,
            uplink_proto::resources::UsageMetric::GpuMemory
        );
        assert!(
            !state.companions[gpu].needs_load(2),
            "the toggle requests the new metric"
        );
        assert_eq!(state.companions[gpu].gpu_view(), GpuView::Memory);
    }

    #[test]
    fn per_app_charts_load_only_while_their_section_is_open() {
        let (_rt, _ctx, mut state) = state_with_series();
        // Cores are closed by default; memory and disk are open.
        let open = state.open_companions();
        assert!(!open.contains(&Companion::Cpu));
        assert!(open.contains(&Companion::Memory));
        assert!(open.contains(&Companion::Disk));
        state.layout.toggle(groups::CPU_CORES_SUBGROUP_ID, false);
        assert!(state.open_companions().contains(&Companion::Cpu));
    }

    #[test]
    fn the_filter_matches_a_pair_by_the_per_app_title_or_an_app_label() {
        let (_rt, ctx, mut state) = state_with_series();
        let visible = |state: &State| -> Vec<&'static str> {
            state
                .visible_groups()
                .iter()
                .flat_map(|g| std::iter::once(&g.section).chain(g.nested.as_ref()))
                .filter(|s| !s.series.is_empty())
                .map(|s| s.key)
                .collect()
        };

        state.filter = "memory by app".into();
        assert_eq!(visible(&state), ["memory"]);

        state.filter = "chrome".into();
        assert!(visible(&state).is_empty());
        let generation = 1;
        let cpu = Companion::Cpu.index();
        state.companions[cpu].begin_load(generation);
        let _ = state.update(
            Message::AppsLoaded {
                generation,
                companion: Companion::Cpu,
                result: Ok(app_reply("Chrome")),
            },
            &mut { ctx },
        );
        assert_eq!(visible(&state), [groups::CPU_CORES_SUBGROUP_ID]);
    }

    #[test]
    fn hovering_one_chart_sets_the_guide_on_the_others_and_leaving_clears_it() {
        let (_rt, mut ctx, mut state) = state_with_series();
        let cores = state.anchors[Companion::Cpu.index()].unwrap();
        let apps = companion_chart_id(Companion::Cpu);

        let _ = state.update(
            Message::Hover {
                chart: system_chart_id(cores),
                ts: Some(5_000),
            },
            &mut ctx,
        );
        assert_eq!(
            state.companions[Companion::Cpu.index()].chart().guide(),
            Some(5_000)
        );
        assert_eq!(
            state.charts[cores].chart().guide(),
            None,
            "the hovered chart draws its own"
        );

        let _ = state.update(
            Message::Hover {
                chart: system_chart_id(cores),
                ts: None,
            },
            &mut ctx,
        );
        assert_eq!(
            state.companions[Companion::Cpu.index()].chart().guide(),
            None
        );

        let _ = state.update(
            Message::Hover {
                chart: apps,
                ts: Some(7_000),
            },
            &mut ctx,
        );
        assert_eq!(state.charts[cores].chart().guide(), Some(7_000));
    }
}
