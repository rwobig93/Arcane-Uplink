//! Timeline tab state: the loaded events, their buckets for the chart and the brushed detail list.

use uplink_proto::installs::{InstallEvent, InstallEventKind, ReliabilityEvent};
use uplink_proto::query::TimeRange;

use super::client::EVENT_LIMIT;
use super::lib::buckets::{
    bucket_install_events, bucket_size_for, count_reliability, snap_selection, BucketSize,
    InstallBucket,
};
use super::lib::calendar::{display_offset, format_time};
use super::lib::precision::precision_display;
use super::lib::reliability_labels::reliability_kind_label;
use super::lib::scope::TimelineScope;
use super::lib::source_labels::source_label;
use super::lib::timeline::{event_kind_label, group_timeline_by_day, version_diff_for};
use super::lib::timeline_export::timeline_export_table;
use crate::format::ExportTable;
use crate::kit::badge::Tone;
use crate::kit::chart::{ChartData, ChartKind, ChartState, Series, Tone as ChartTone};
use crate::kit::range_picker::TimeRangePreset;
use crate::motion::MotionClock;
use crate::shell::selection::name_matches;
use crate::theme::Palette;

/// Most rows the detail list renders; the chart brush or a shorter range narrows it.
pub const LIST_LIMIT: usize = 400;

pub const DEFAULT_PRESET: TimeRangePreset = TimeRangePreset::SevenDays;

/// Chart series in legend order. The labels are the keys the chart stores its hidden state by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineSeries {
    Installed,
    Updated,
    Removed,
    Failed,
    Reliability,
}

impl TimelineSeries {
    pub fn label(self) -> &'static str {
        match self {
            Self::Installed => "Installed",
            Self::Updated => "Updated",
            Self::Removed => "Removed",
            Self::Failed => "Install failed",
            Self::Reliability => "Reliability",
        }
    }

    pub fn of(kind: &InstallEventKind) -> Self {
        match kind {
            InstallEventKind::Installed => Self::Installed,
            InstallEventKind::Uninstalled => Self::Removed,
            InstallEventKind::Updated { .. } => Self::Updated,
            InstallEventKind::Failed { .. } => Self::Failed,
        }
    }
}

/// One install event as shown in the day-grouped list.
#[derive(Debug, Clone, PartialEq)]
pub struct EventLine {
    /// Position of the record in the loaded events.
    pub index: usize,
    pub time: String,
    pub muted: bool,
    pub kind: &'static str,
    pub package: String,
    pub diff: Option<String>,
    pub precision: &'static str,
    pub precision_tone: Tone,
    pub via: String,
}

impl EventLine {
    fn new(index: usize, event: &InstallEvent) -> Self {
        let precision = precision_display(event.precision);
        Self {
            index,
            time: format_time(event.ts_unix_ms, display_offset()),
            muted: precision.muted,
            kind: event_kind_label(&event.kind),
            package: event.package.name.clone(),
            diff: version_diff_for(event).map(|d| format!("{} -> {}", d.from, d.to)),
            precision: precision.label,
            precision_tone: precision.tone,
            via: format!("via {}", source_label(&event.detected_by)),
        }
    }
}

/// One reliability marker row.
#[derive(Debug, Clone, PartialEq)]
pub struct ReliabilityLine {
    /// Position of the record in the loaded reliability events.
    pub index: usize,
    pub time: String,
    pub kind: &'static str,
    pub app: String,
    pub message: Option<String>,
}

impl ReliabilityLine {
    fn new(index: usize, event: &ReliabilityEvent) -> Self {
        Self {
            index,
            time: format_time(event.ts_unix_ms, display_offset()),
            kind: reliability_kind_label(event.kind),
            app: event.app_name.clone(),
            message: event.message.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ListItem {
    Day(String),
    Event(EventLine),
    Reliability(ReliabilityLine),
}

#[derive(Debug)]
pub struct TimelineState {
    preset: TimeRangePreset,
    range: TimeRange,
    events: Vec<InstallEvent>,
    reliability: Vec<ReliabilityEvent>,
    /// Reliability records as loaded, before the scope narrows them; the scope can learn the
    /// application identity after they arrive.
    loaded_reliability: Vec<ReliabilityEvent>,
    show_reliability: bool,
    scope: Option<TimelineScope>,
    /// The scoped moment is older than the longest range.
    outside_history: bool,
    /// The agent returned as many events as it will, so older ones may be missing.
    hit_event_limit: bool,
    buckets: Vec<InstallBucket>,
    size: BucketSize,
    chart: ChartState,
    selection: Option<TimeRange>,
    list: Vec<ListItem>,
    /// Rows the selection holds after the list limit, with hidden series left out.
    list_total: usize,
    /// Rows the selection holds before any series is hidden.
    selection_total: usize,
}

impl TimelineState {
    pub fn new(now_ms: i64) -> Self {
        let range = DEFAULT_PRESET.window_ending_at(now_ms);
        Self {
            preset: DEFAULT_PRESET,
            range,
            events: Vec::new(),
            reliability: Vec::new(),
            loaded_reliability: Vec::new(),
            show_reliability: false,
            scope: None,
            outside_history: false,
            hit_event_limit: false,
            buckets: Vec::new(),
            size: bucket_size_for(range.start_unix_ms, range.end_unix_ms),
            chart: ChartState::new(ChartKind::StackedBar),
            selection: None,
            list: Vec::new(),
            list_total: 0,
            selection_total: 0,
        }
    }

    pub fn preset(&self) -> TimeRangePreset {
        self.preset
    }

    pub fn range(&self) -> TimeRange {
        self.range
    }

    pub fn chart(&self) -> &ChartState {
        &self.chart
    }

    /// Shows or hides a chart series and filters the list to match.
    pub fn toggle_series(&mut self, index: usize, clock: &MotionClock) {
        self.chart.toggle_series(index, clock);
        self.rebuild_list();
    }

    /// Whether every chart series is hidden, which leaves the list empty.
    pub fn all_series_hidden(&self) -> bool {
        let series = self.chart.data().series.len();
        series > 0 && (0..series).all(|i| self.chart.is_hidden(i))
    }

    pub fn selection(&self) -> Option<TimeRange> {
        self.selection
    }

    pub fn list(&self) -> &[ListItem] {
        &self.list
    }

    pub fn list_total(&self) -> usize {
        self.list_total
    }

    pub fn selection_total(&self) -> usize {
        self.selection_total
    }

    pub fn show_reliability(&self) -> bool {
        self.show_reliability
    }

    pub fn reliability_len(&self) -> usize {
        self.reliability.len()
    }

    /// The install event behind a rendered row, `None` once a reload has shrunk the list.
    pub fn event_at(&self, index: usize) -> Option<&InstallEvent> {
        self.events.get(index)
    }

    pub fn reliability_at(&self, index: usize) -> Option<&ReliabilityEvent> {
        self.reliability.get(index)
    }

    /// Index of the install event the list shows first, or the first one of the package called
    /// `package`.
    pub fn listed_event(&self, package: Option<&str>) -> Option<usize> {
        self.list.iter().find_map(|item| match item {
            ListItem::Event(line)
                if package.is_none_or(|name| name_matches(&line.package, name)) =>
            {
                Some(line.index)
            }
            _ => None,
        })
    }

    /// Key of the package called `name` in the loaded events.
    pub fn key_for_package(&self, name: &str) -> Option<String> {
        self.events
            .iter()
            .find(|event| name_matches(&event.package.name, name))
            .map(|event| event.package.key.0.clone())
    }

    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    /// Moves to a new preset ending at `now_ms`; the brush no longer applies to the new range.
    pub fn set_preset(&mut self, preset: TimeRangePreset, now_ms: i64) {
        self.preset = preset;
        self.range = preset.window_ending_at(now_ms);
        self.selection = None;
    }

    /// Slides the current preset's window to end at `now_ms` (used when reloading).
    pub fn refresh_range(&mut self, now_ms: i64) {
        self.range = self.preset.window_ending_at(now_ms);
    }

    pub fn set_show_reliability(&mut self, show: bool, clock: &MotionClock, palette: &Palette) {
        self.show_reliability = show;
        if !show {
            self.reliability.clear();
            self.loaded_reliability.clear();
        }
        self.rebuild(clock, palette);
    }

    pub fn scope(&self) -> Option<&TimelineScope> {
        self.scope.as_ref()
    }

    pub fn outside_history(&self) -> bool {
        self.outside_history
    }

    pub fn hit_event_limit(&self) -> bool {
        self.hit_event_limit
    }

    /// Narrows the timeline to one package; the caller reloads so the events fit the scope.
    pub fn set_scope(&mut self, scope: TimelineScope, outside_history: bool) {
        self.scope = Some(scope);
        self.outside_history = outside_history;
        self.selection = None;
    }

    /// Lifts the scope; the caller reloads to bring the other packages back.
    pub fn clear_scope(&mut self) {
        self.scope = None;
        self.outside_history = false;
    }

    pub fn set_events(
        &mut self,
        mut events: Vec<InstallEvent>,
        clock: &MotionClock,
        palette: &Palette,
    ) {
        self.hit_event_limit = events.len() >= EVENT_LIMIT as usize;
        if let Some(scope) = &mut self.scope {
            scope.learn(&events);
            events.retain(|e| scope.matches_install(e));
        }
        self.events = events;
        self.reliability = self.scoped_reliability();
        self.rebuild(clock, palette);
    }

    pub fn set_reliability(
        &mut self,
        events: Vec<ReliabilityEvent>,
        clock: &MotionClock,
        palette: &Palette,
    ) {
        self.loaded_reliability = events;
        self.reliability = self.scoped_reliability();
        self.rebuild(clock, palette);
    }

    fn scoped_reliability(&self) -> Vec<ReliabilityEvent> {
        match &self.scope {
            Some(scope) => self
                .loaded_reliability
                .iter()
                .filter(|e| scope.matches_reliability(e))
                .cloned()
                .collect(),
            None => self.loaded_reliability.clone(),
        }
    }

    /// Applies a brushed range, snapped to bucket edges. Returns whether a selection resulted.
    pub fn brush(&mut self, brushed: TimeRange) -> bool {
        self.selection = snap_selection(&self.buckets, self.size, brushed);
        self.rebuild_list();
        self.selection.is_some()
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.rebuild_list();
    }

    /// Rebuilds the buckets and rows after the zone or clock style changed.
    pub fn refresh_time_settings(&mut self, clock: &MotionClock, palette: &Palette) {
        self.rebuild(clock, palette);
    }

    /// Export of every loaded event: the brush never narrows it.
    pub fn export_table(&self) -> ExportTable {
        timeline_export_table(&self.events)
    }

    fn rebuild(&mut self, clock: &MotionClock, palette: &Palette) {
        self.size = bucket_size_for(self.range.start_unix_ms, self.range.end_unix_ms);
        self.buckets = bucket_install_events(
            &self.events,
            self.range.start_unix_ms,
            self.range.end_unix_ms,
            display_offset(),
        );
        if self
            .selection
            .is_some_and(|s| !self.buckets.iter().any(|b| s.contains(b.start_unix_ms)))
        {
            self.selection = None;
        }
        self.rebuild_chart(clock, palette);
        self.rebuild_list();
    }

    fn rebuild_chart(&mut self, clock: &MotionClock, _palette: &Palette) {
        let xs: Vec<i64> = self.buckets.iter().map(|b| b.start_unix_ms).collect();
        let column = |f: fn(&InstallBucket) -> u32| -> Vec<Option<f32>> {
            self.buckets.iter().map(|b| Some(f(b) as f32)).collect()
        };
        let mut data = ChartData::new(xs)
            .with_series(
                Series::new(TimelineSeries::Installed.label(), column(|b| b.installed))
                    .tone(ChartTone::Success),
            )
            .with_series(
                Series::new(TimelineSeries::Updated.label(), column(|b| b.updated))
                    .tone(ChartTone::Info),
            )
            .with_series(
                Series::new(TimelineSeries::Removed.label(), column(|b| b.uninstalled))
                    .tone(ChartTone::Warning),
            )
            .with_series(
                Series::new(TimelineSeries::Failed.label(), column(|b| b.failed))
                    .tone(ChartTone::Danger),
            );
        if self.show_reliability {
            let counts = count_reliability(
                &self.buckets,
                &self.reliability,
                self.size,
                display_offset(),
            );
            data = data.with_series(
                Series::new(
                    TimelineSeries::Reliability.label(),
                    counts.into_iter().map(|c| Some(c as f32)).collect(),
                )
                .tone(ChartTone::Accent),
            );
        }
        // Pad half a bucket so the first and last bars are not clipped by the plot edge.
        let half = self.size.duration_ms() / 2;
        let window = match (self.buckets.first(), self.buckets.last()) {
            (Some(first), Some(last)) => Some(TimeRange::new(
                first.start_unix_ms - half,
                last.start_unix_ms + half,
            )),
            _ => None,
        };
        self.chart.set_data(data, clock);
        self.chart.set_window(window, clock);
    }

    /// Whether the chart hides the series; a series absent from the chart data is not hidden.
    fn series_hidden(&self, series: TimelineSeries) -> bool {
        self.chart
            .data()
            .series
            .iter()
            .position(|s| s.label == series.label())
            .is_some_and(|i| self.chart.is_hidden(i))
    }

    fn rebuild_list(&mut self) {
        let in_selection = |ts: i64| self.selection.is_none_or(|s| s.contains(ts));
        let crash_rows = if self.show_reliability {
            self.reliability
                .iter()
                .filter(|e| in_selection(e.ts_unix_ms))
                .count()
        } else {
            0
        };
        self.selection_total = self
            .events
            .iter()
            .filter(|e| in_selection(e.ts_unix_ms))
            .count()
            + crash_rows;

        let installs = self.events.iter().enumerate().filter(|(_, e)| {
            in_selection(e.ts_unix_ms) && !self.series_hidden(TimelineSeries::of(&e.kind))
        });
        let crashes = self.reliability.iter().enumerate().filter(|(_, e)| {
            self.show_reliability
                && in_selection(e.ts_unix_ms)
                && !self.series_hidden(TimelineSeries::Reliability)
        });
        let days = group_timeline_by_day(installs, crashes, display_offset());

        self.list_total = days
            .iter()
            .map(|d| d.events.len() + d.reliability_events.len())
            .sum();
        let mut list = Vec::new();
        let mut rows = 0;
        'days: for day in &days {
            list.push(ListItem::Day(day.label.clone()));
            for &(index, event) in &day.events {
                if rows == LIST_LIMIT {
                    break 'days;
                }
                list.push(ListItem::Event(EventLine::new(index, event)));
                rows += 1;
            }
            for &(index, event) in &day.reliability_events {
                if rows == LIST_LIMIT {
                    break 'days;
                }
                list.push(ListItem::Reliability(ReliabilityLine::new(index, event)));
                rows += 1;
            }
        }
        self.list = list;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::calendar::HOUR_MS;
    use crate::features::installs::lib::fixtures::{event, reliability};
    use uplink_proto::installs::InstallEventKind;

    const NOW: i64 = 1_789_430_400_000 + 12 * HOUR_MS;

    fn setup() -> (TimelineState, MotionClock, Palette) {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let mut state = TimelineState::new(NOW);
        state.set_preset(TimeRangePreset::OneDay, NOW);
        (state, clock, Palette::default())
    }

    #[test]
    fn brushing_filters_the_detail_list() {
        let (mut state, clock, palette) = setup();
        let early = NOW - 20 * HOUR_MS;
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![
                event(InstallEventKind::Installed, early),
                event(InstallEventKind::Installed, late),
            ],
            &clock,
            &palette,
        );
        assert_eq!(state.list_total(), 2);

        assert!(state.brush(TimeRange::new(late - HOUR_MS / 2, late + HOUR_MS)));
        assert_eq!(state.list_total(), 1);
        let selection = state.selection().unwrap();
        assert!(selection.contains(late));
        assert!(!selection.contains(early));

        state.clear_selection();
        assert_eq!(state.list_total(), 2);
    }

    #[test]
    fn list_times_follow_the_clock_style_after_a_refresh() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H24);
        let (mut state, clock, palette) = setup();
        state.set_events(
            vec![event(InstallEventKind::Installed, NOW - 2 * HOUR_MS)],
            &clock,
            &palette,
        );
        let time_of = |state: &TimelineState| {
            state.list().iter().find_map(|item| match item {
                ListItem::Event(line) => Some(line.time.clone()),
                _ => None,
            })
        };
        let before = time_of(&state).unwrap();
        ClockStyle::apply(ClockStyle::H12);
        state.refresh_time_settings(&clock, &palette);
        let after = time_of(&state).unwrap();
        assert_ne!(before, after);
        assert!(after.ends_with("M"));
    }

    #[test]
    fn reliability_rows_only_appear_while_the_overlay_is_on() {
        let (mut state, clock, palette) = setup();
        state.set_events(Vec::new(), &clock, &palette);
        state.set_show_reliability(true, &clock, &palette);
        state.set_reliability(vec![reliability(NOW - HOUR_MS)], &clock, &palette);
        assert_eq!(state.list_total(), 1);
        assert_eq!(state.chart().data().series.len(), 5);

        state.set_show_reliability(false, &clock, &palette);
        assert_eq!(state.list_total(), 0);
        assert_eq!(state.chart().data().series.len(), 4);
    }

    #[test]
    fn the_list_is_capped_but_reports_the_full_count() {
        let (mut state, clock, palette) = setup();
        let events = (0..LIST_LIMIT as i64 + 25)
            .map(|i| event(InstallEventKind::Installed, NOW - HOUR_MS - i))
            .collect();
        state.set_events(events, &clock, &palette);
        assert_eq!(state.list_total(), LIST_LIMIT + 25);
        let rows = state
            .list()
            .iter()
            .filter(|i| !matches!(i, ListItem::Day(_)))
            .count();
        assert_eq!(rows, LIST_LIMIT);
    }

    #[test]
    fn export_covers_every_event_regardless_of_the_brush() {
        let (mut state, clock, palette) = setup();
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![
                event(InstallEventKind::Installed, NOW - 20 * HOUR_MS),
                event(InstallEventKind::Installed, late),
            ],
            &clock,
            &palette,
        );
        state.brush(TimeRange::new(late, late + HOUR_MS));
        assert_eq!(state.export_table().rows.len(), 2);
    }

    #[test]
    fn rows_point_at_their_source_record_after_a_brush() {
        let (mut state, clock, palette) = setup();
        let early = NOW - 20 * HOUR_MS;
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![
                event(InstallEventKind::Installed, early),
                event(InstallEventKind::Installed, late),
            ],
            &clock,
            &palette,
        );
        state.set_show_reliability(true, &clock, &palette);
        state.set_reliability(
            vec![reliability(early), reliability(late)],
            &clock,
            &palette,
        );
        state.brush(TimeRange::new(late - HOUR_MS / 2, late + HOUR_MS));

        let mut seen = 0;
        for item in state.list() {
            match item {
                ListItem::Event(line) => {
                    assert_eq!(line.index, 1);
                    assert_eq!(state.event_at(line.index).unwrap().ts_unix_ms, late);
                    seen += 1;
                }
                ListItem::Reliability(line) => {
                    assert_eq!(line.index, 1);
                    assert_eq!(state.reliability_at(line.index).unwrap().ts_unix_ms, late);
                    seen += 1;
                }
                ListItem::Day(_) => {}
            }
        }
        assert_eq!(seen, 2);
        assert!(state.event_at(2).is_none());
        assert!(state.reliability_at(2).is_none());
    }

    #[test]
    fn hiding_a_series_removes_its_rows_from_the_list() {
        let (mut state, clock, palette) = setup();
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![
                event(InstallEventKind::Installed, late - HOUR_MS),
                event(InstallEventKind::Updated { from_version: None }, late),
            ],
            &clock,
            &palette,
        );
        assert_eq!(state.list_total(), 2);

        state.toggle_series(1, &clock);
        assert!(state.chart().is_hidden(1));
        assert_eq!(state.list_total(), 1);
        assert_eq!(state.selection_total(), 2);

        state.toggle_series(1, &clock);
        assert_eq!(state.list_total(), 2);
    }

    #[test]
    fn hidden_series_survive_a_reload() {
        let (mut state, clock, palette) = setup();
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![event(
                InstallEventKind::Updated { from_version: None },
                late,
            )],
            &clock,
            &palette,
        );
        state.toggle_series(1, &clock);
        assert_eq!(state.list_total(), 0);

        state.set_events(
            vec![
                event(InstallEventKind::Installed, late),
                event(InstallEventKind::Updated { from_version: None }, late),
            ],
            &clock,
            &palette,
        );
        assert_eq!(state.list_total(), 1);
    }

    #[test]
    fn hiding_reliability_removes_crash_rows() {
        let (mut state, clock, palette) = setup();
        state.set_events(
            vec![event(InstallEventKind::Installed, NOW - 2 * HOUR_MS)],
            &clock,
            &palette,
        );
        state.set_show_reliability(true, &clock, &palette);
        state.set_reliability(vec![reliability(NOW - HOUR_MS)], &clock, &palette);
        assert_eq!(state.list_total(), 2);

        state.toggle_series(4, &clock);
        assert_eq!(state.list_total(), 1);
        assert!(state
            .list()
            .iter()
            .all(|item| !matches!(item, ListItem::Reliability(_))));
    }

    #[test]
    fn all_hidden_gives_empty_list() {
        let (mut state, clock, palette) = setup();
        state.set_events(
            vec![
                event(InstallEventKind::Installed, NOW - 2 * HOUR_MS),
                event(
                    InstallEventKind::Updated { from_version: None },
                    NOW - HOUR_MS,
                ),
            ],
            &clock,
            &palette,
        );
        for index in 0..4 {
            state.toggle_series(index, &clock);
        }
        assert!(state.all_series_hidden());
        assert!(state.list().is_empty());
        assert_eq!(state.list_total(), 0);
        assert_eq!(state.selection_total(), 2);
    }

    #[test]
    fn filtered_rows_still_point_at_their_source_record() {
        let (mut state, clock, palette) = setup();
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![
                event(InstallEventKind::Installed, NOW - 20 * HOUR_MS),
                event(InstallEventKind::Updated { from_version: None }, late),
                event(InstallEventKind::Installed, late - HOUR_MS),
            ],
            &clock,
            &palette,
        );
        state.toggle_series(1, &clock);

        let lines: Vec<usize> = state
            .list()
            .iter()
            .filter_map(|item| match item {
                ListItem::Event(line) => Some(line.index),
                _ => None,
            })
            .collect();
        assert_eq!(lines, vec![2, 0]);
        for index in lines {
            let record = state.event_at(index).unwrap();
            assert!(matches!(record.kind, InstallEventKind::Installed));
        }
    }
}
