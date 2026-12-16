//! Timeline tab state: the loaded events, their per-group buckets for the chart and the brushed
//! day-grouped list.

use uplink_proto::events::EventRecord;
use uplink_proto::query::TimeRange;

use super::lib::{is_unstored_twin, newest_first_key, KindGroup};
use crate::copy::CriticalityLabels;
use crate::features::installs::lib::calendar::{display_offset, format_date_time, format_time};
use crate::format::{ExportCell, ExportTable};
use crate::kit::chart::{ChartData, ChartKind, ChartState, Series, Tone as ChartTone};
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::timeline::{bucket_items, bucket_size_for, group_by_day, BucketSize};
use crate::motion::MotionClock;

/// Events requested for the range; a full answer means older events may exist.
pub const LOAD_LIMIT: u32 = 5_000;

/// Most rows the detail list renders; the chart brush or a shorter range narrows it.
pub const LIST_LIMIT: usize = 400;

pub const DEFAULT_PRESET: TimeRangePreset = TimeRangePreset::SevenDays;

const GROUPS: usize = KindGroup::ALL.len();

const EXPORT_COLUMNS: [&str; 7] = [
    "Date and time",
    "Timestamp (unix ms)",
    "Group",
    "Kind",
    "Criticality",
    "Title",
    "Summary",
];

/// Chart series index of a group; the series follow [`KindGroup::ALL`].
fn series_index(group: KindGroup) -> usize {
    KindGroup::ALL
        .iter()
        .position(|candidate| *candidate == group)
        .unwrap_or(0)
}

fn series_tone(group: KindGroup) -> ChartTone {
    match group {
        KindGroup::Network => ChartTone::Info,
        KindGroup::Installs => ChartTone::Success,
        KindGroup::Updates => ChartTone::Accent,
        KindGroup::SystemFiles => ChartTone::Warning,
        KindGroup::Devices => ChartTone::Accent2,
        KindGroup::Reachability => ChartTone::Danger,
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    start_unix_ms: i64,
    counts: [u32; GROUPS],
}

/// One event as shown in the day-grouped list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLine {
    /// Position of the record in the loaded events.
    pub index: usize,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListItem {
    Day(String),
    Event(EventLine),
}

#[derive(Debug)]
pub struct TimelineState {
    preset: TimeRangePreset,
    range: TimeRange,
    /// Newest first.
    events: Vec<EventRecord>,
    /// Whether the load hit [`LOAD_LIMIT`], so the oldest events of the range are missing.
    capped: bool,
    buckets: Vec<Bucket>,
    size: BucketSize,
    chart: ChartState,
    selection: Option<TimeRange>,
    list: Vec<ListItem>,
    /// Rows the selection holds after hidden series are left out, before the list limit.
    list_total: usize,
    /// Rows the selection holds before any series is hidden.
    selection_total: usize,
    /// Events were added since the buckets and rows were last built.
    stale: bool,
}

impl TimelineState {
    pub fn new(now_ms: i64) -> Self {
        let range = DEFAULT_PRESET.window_ending_at(now_ms);
        Self {
            preset: DEFAULT_PRESET,
            range,
            events: Vec::new(),
            capped: false,
            buckets: Vec::new(),
            size: bucket_size_for(range.start_unix_ms, range.end_unix_ms),
            chart: ChartState::new(ChartKind::StackedBar),
            selection: None,
            list: Vec::new(),
            list_total: 0,
            selection_total: 0,
            stale: false,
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

    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    pub fn capped(&self) -> bool {
        self.capped
    }

    /// The event behind a rendered row, `None` once a reload has shrunk the list.
    pub fn event_at(&self, index: usize) -> Option<&EventRecord> {
        self.events.get(index)
    }

    pub fn get(&self, id: i64) -> Option<&EventRecord> {
        self.events.iter().find(|record| record.id == id)
    }

    /// Marks a loaded event read; returns whether it was unread.
    pub fn mark_read(&mut self, id: i64) -> bool {
        match self.events.iter_mut().find(|record| record.id == id) {
            Some(record) if super::lib::is_unread(record) => {
                record.read = true;
                true
            }
            _ => false,
        }
    }

    /// Whether every chart series is hidden, which leaves the list empty.
    pub fn all_series_hidden(&self) -> bool {
        let series = self.chart.data().series.len();
        series > 0 && (0..series).all(|i| self.chart.is_hidden(i))
    }

    /// Shows or hides a chart series and filters the list to match.
    pub fn toggle_series(&mut self, index: usize, clock: &MotionClock) {
        self.chart.toggle_series(index, clock);
        self.rebuild_list();
    }

    /// Moves to a new preset ending at `now_ms`; the brush no longer applies to the new range.
    pub fn set_preset(&mut self, preset: TimeRangePreset, now_ms: i64) {
        self.preset = preset;
        self.range = preset.window_ending_at(now_ms);
        self.selection = None;
    }

    /// Slides the current preset's window to end at `now_ms`.
    pub fn refresh_range(&mut self, now_ms: i64) {
        self.range = self.preset.window_ending_at(now_ms);
    }

    pub fn set_events(
        &mut self,
        mut events: Vec<EventRecord>,
        capped: bool,
        clock: &MotionClock,
    ) {
        events.sort_by_key(newest_first_key);
        self.events = events;
        self.capped = capped;
        self.rebuild(clock);
    }

    /// Adds a live event and slides the window to `now_ms`; events that fell out of the window
    /// are dropped. Returns whether the event was new.
    pub fn append(&mut self, record: EventRecord, now_ms: i64, clock: &MotionClock) -> bool {
        if self.events.iter().any(|known| known.id == record.id) {
            return false;
        }
        self.insert_live(record, now_ms);
        self.rebuild(clock);
        true
    }

    /// Like `append`, but leaves the buckets and rows stale until `flush`, for a page nobody
    /// is looking at. Returns whether the event was new.
    pub fn append_deferred(&mut self, record: EventRecord, now_ms: i64) -> bool {
        if self.events.iter().any(|known| known.id == record.id) {
            return false;
        }
        self.insert_live(record, now_ms);
        self.stale = true;
        true
    }

    /// Rebuilds the buckets and rows once if deferred events arrived since the last build.
    pub fn flush(&mut self, clock: &MotionClock) -> bool {
        if !self.stale {
            return false;
        }
        self.rebuild(clock);
        true
    }

    pub fn is_stale(&self) -> bool {
        self.stale
    }

    fn insert_live(&mut self, record: EventRecord, now_ms: i64) {
        self.refresh_range(now_ms);
        self.events
            .retain(|known| !is_unstored_twin(known, &record));
        let key = newest_first_key(&record);
        let at = self
            .events
            .partition_point(|known| newest_first_key(known) < key);
        self.events.insert(at, record);
        let start = self.range.start_unix_ms;
        self.events.retain(|event| event.ts_unix_ms >= start);
    }

    /// Applies a brushed range, snapped to bucket edges. Returns whether a selection resulted.
    pub fn brush(&mut self, brushed: TimeRange) -> bool {
        self.selection = self.snap(brushed);
        self.rebuild_list();
        self.selection.is_some()
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.rebuild_list();
    }

    /// Export of every loaded event: the brush and hidden series never narrow it.
    /// Rebuilds the buckets and rows after the zone or clock style changed.
    pub fn refresh_time_settings(&mut self, clock: &MotionClock) {
        self.rebuild(clock);
    }

    pub fn export_table(&self) -> ExportTable {
        let offset = display_offset();
        ExportTable::from_rows(EXPORT_COLUMNS, &self.events, |event| {
            vec![
                ExportCell::from(format_date_time(event.ts_unix_ms, offset)),
                ExportCell::from(event.ts_unix_ms),
                ExportCell::from(KindGroup::of(&event.kind).map(KindGroup::label)),
                ExportCell::from(event.kind.id().into_owned()),
                ExportCell::from(CriticalityLabels::name(event.criticality)),
                ExportCell::from(event.title.as_str()),
                ExportCell::from(event.summary.as_str()),
            ]
        })
    }

    /// Selects every bucket whose start lies inside the brush, or the nearest bucket when the
    /// brush covers none; the result spans the first selected bucket to the end of the last.
    fn snap(&self, brushed: TimeRange) -> Option<TimeRange> {
        let inside: Vec<_> = self
            .buckets
            .iter()
            .filter(|b| brushed.contains(b.start_unix_ms))
            .collect();
        let (first, last) = match (inside.first(), inside.last()) {
            (Some(first), Some(last)) => (first.start_unix_ms, last.start_unix_ms),
            _ => {
                let middle = brushed.start_unix_ms + brushed.duration_ms() / 2;
                let nearest = self
                    .buckets
                    .iter()
                    .min_by_key(|b| (b.start_unix_ms - middle).abs())?;
                (nearest.start_unix_ms, nearest.start_unix_ms)
            }
        };
        Some(TimeRange::new(first, last + self.size.duration_ms()))
    }

    fn rebuild(&mut self, clock: &MotionClock) {
        self.stale = false;
        self.size = bucket_size_for(self.range.start_unix_ms, self.range.end_unix_ms);
        self.buckets = bucket_items(
            &self.events,
            self.range.start_unix_ms,
            self.range.end_unix_ms,
            display_offset(),
            |event| event.ts_unix_ms,
            |start_unix_ms| Bucket {
                start_unix_ms,
                counts: [0; GROUPS],
            },
            |bucket, event| {
                if let Some(group) = KindGroup::of(&event.kind) {
                    bucket.counts[series_index(group)] += 1;
                }
            },
        );
        if self
            .selection
            .is_some_and(|s| !self.buckets.iter().any(|b| s.contains(b.start_unix_ms)))
        {
            self.selection = None;
        }
        self.rebuild_chart(clock);
        self.rebuild_list();
    }

    fn rebuild_chart(&mut self, clock: &MotionClock) {
        let xs: Vec<i64> = self.buckets.iter().map(|b| b.start_unix_ms).collect();
        let mut data = ChartData::new(xs);
        for group in KindGroup::ALL {
            let column = self
                .buckets
                .iter()
                .map(|b| Some(b.counts[series_index(group)] as f32))
                .collect();
            data = data.with_series(Series::new(group.label(), column).tone(series_tone(group)));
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

    /// Events of a kind from a newer agent belong to no group and so to no series; they are
    /// left out of the chart and the list but stay in the export.
    fn rebuild_list(&mut self) {
        let in_selection = |ts: i64| self.selection.is_none_or(|s| s.contains(ts));
        let grouped = |event: &EventRecord| KindGroup::of(&event.kind);

        self.selection_total = self
            .events
            .iter()
            .filter(|e| grouped(e).is_some() && in_selection(e.ts_unix_ms))
            .count();

        let visible: Vec<(usize, &EventRecord)> = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                in_selection(e.ts_unix_ms)
                    && grouped(e).is_some_and(|g| !self.chart.is_hidden(series_index(g)))
            })
            .collect();
        let days = group_by_day(&visible, |(_, e)| e.ts_unix_ms, display_offset());

        self.list_total = visible.len();
        let mut list = Vec::new();
        let mut rows = 0;
        'days: for day in &days {
            list.push(ListItem::Day(day.label.clone()));
            for &&(index, event) in &day.items {
                if rows == LIST_LIMIT {
                    break 'days;
                }
                list.push(ListItem::Event(EventLine {
                    index,
                    time: format_time(event.ts_unix_ms, display_offset()),
                }));
                rows += 1;
            }
        }
        self.list = list;
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{Criticality, EventKind};

    use super::*;
    use crate::features::installs::lib::calendar::HOUR_MS;

    const NOW: i64 = 1_789_430_400_000 + 12 * HOUR_MS;

    fn event(id: i64, kind: EventKind, criticality: Criticality, ts: i64) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: ts,
            kind,
            criticality,
            title: format!("Title {id}"),
            summary: "Summary".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        }
    }

    fn installed(id: i64, ts: i64) -> EventRecord {
        event(id, EventKind::InstallAdded, Criticality::Event, ts)
    }

    fn setup() -> (TimelineState, MotionClock) {
        let clock = MotionClock::new(std::time::Instant::now(), true);
        let mut state = TimelineState::new(NOW);
        state.set_preset(TimeRangePreset::OneDay, NOW);
        (state, clock)
    }

    fn row_count(state: &TimelineState) -> usize {
        state
            .list()
            .iter()
            .filter(|item| matches!(item, ListItem::Event(_)))
            .count()
    }

    #[test]
    fn list_times_follow_the_clock_style_after_a_refresh() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H24);
        let (mut state, clock) = setup();
        state.set_events(vec![installed(1, NOW - 2 * HOUR_MS)], false, &clock);
        let time_of = |state: &TimelineState| {
            state.list().iter().find_map(|item| match item {
                ListItem::Event(line) => Some(line.time.clone()),
                ListItem::Day(_) => None,
            })
        };
        let before = time_of(&state).unwrap();
        ClockStyle::apply(ClockStyle::H12);
        state.refresh_time_settings(&clock);
        let after = time_of(&state).unwrap();
        assert_ne!(before, after);
        assert!(after.ends_with("M"));
    }

    #[test]
    fn there_is_one_series_per_group() {
        let (mut state, clock) = setup();
        state.set_events(Vec::new(), false, &clock);
        assert_eq!(state.chart().data().series.len(), 6);
    }

    #[test]
    fn brushing_filters_the_detail_list() {
        let (mut state, clock) = setup();
        let early = NOW - 20 * HOUR_MS;
        let late = NOW - 2 * HOUR_MS;
        state.set_events(vec![installed(2, late), installed(1, early)], false, &clock);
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
    fn the_list_is_capped_but_reports_the_full_count() {
        let (mut state, clock) = setup();
        let events = (0..LIST_LIMIT as i64 + 25)
            .map(|i| installed(i, NOW - HOUR_MS - i))
            .collect();
        state.set_events(events, false, &clock);
        assert_eq!(state.list_total(), LIST_LIMIT + 25);
        assert_eq!(row_count(&state), LIST_LIMIT);
    }

    #[test]
    fn export_covers_every_event_regardless_of_the_brush_and_hidden_series() {
        let (mut state, clock) = setup();
        let late = NOW - 2 * HOUR_MS;
        state.set_events(
            vec![
                installed(2, late),
                event(3, EventKind::Other("future".into()), Criticality::Log, late),
                installed(1, NOW - 20 * HOUR_MS),
            ],
            false,
            &clock,
        );
        state.brush(TimeRange::new(late, late + HOUR_MS));
        state.toggle_series(series_index(KindGroup::Installs), &clock);
        assert_eq!(state.export_table().rows.len(), 3);
    }

    #[test]
    fn a_log_criticality_row_is_bucketed() {
        let (mut state, clock) = setup();
        state.set_events(
            vec![event(
                1,
                EventKind::NetworkThroughput,
                Criticality::Log,
                NOW - HOUR_MS,
            )],
            false,
            &clock,
        );
        let network = series_index(KindGroup::Network);
        let total: f32 = state.chart().data().series[network]
            .values
            .iter()
            .flatten()
            .sum();
        assert_eq!(total, 1.0);
        assert_eq!(state.list_total(), 1);
    }

    #[test]
    fn hiding_a_series_removes_its_rows_from_the_list() {
        let (mut state, clock) = setup();
        state.set_events(
            vec![
                event(2, EventKind::DeviceAdded, Criticality::Event, NOW - HOUR_MS),
                installed(1, NOW - 2 * HOUR_MS),
            ],
            false,
            &clock,
        );
        state.toggle_series(series_index(KindGroup::Devices), &clock);
        assert_eq!(state.list_total(), 1);
        assert_eq!(state.selection_total(), 2);
        state.toggle_series(series_index(KindGroup::Devices), &clock);
        assert_eq!(state.list_total(), 2);
    }

    #[test]
    fn rows_point_at_their_source_record() {
        let (mut state, clock) = setup();
        state.set_events(
            vec![installed(2, NOW - HOUR_MS), installed(1, NOW - 3 * HOUR_MS)],
            false,
            &clock,
        );
        let ids: Vec<i64> = state
            .list()
            .iter()
            .filter_map(|item| match item {
                ListItem::Event(line) => state.event_at(line.index).map(|e| e.id),
                ListItem::Day(_) => None,
            })
            .collect();
        assert_eq!(ids, [2, 1]);
    }

    #[test]
    fn an_appended_event_lands_in_the_list_once() {
        let (mut state, clock) = setup();
        state.set_events(vec![installed(1, NOW - 2 * HOUR_MS)], false, &clock);
        assert!(state.append(installed(2, NOW + 1_000), NOW + 2_000, &clock));
        assert!(!state.append(installed(2, NOW + 1_000), NOW + 2_000, &clock));
        assert_eq!(state.list_total(), 2);
        assert_eq!(state.event_at(0).map(|e| e.id), Some(2));
    }

    #[test]
    fn a_stored_copy_replaces_the_unstored_one_in_time_order() {
        let (mut state, clock) = setup();
        state.set_events(vec![installed(1, NOW - 2 * HOUR_MS)], false, &clock);
        assert!(state.append(installed(-1, NOW + 1_000), NOW + 2_000, &clock));
        assert_eq!(state.event_at(0).map(|e| e.id), Some(-1));
        let mut stored = installed(-1, NOW + 1_000);
        stored.id = 7;
        stored.title = "Title -1".into();
        assert!(state.append(stored, NOW + 2_000, &clock));
        assert_eq!(state.event_count(), 2);
        assert_eq!(state.event_at(0).map(|e| e.id), Some(7));
    }
}
