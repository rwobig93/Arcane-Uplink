//! The entries table under the History chart: the servers behind the chart's visible window, or
//! behind the one-minute bucket under the pointer while it hovers a chart point.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Length, Task};
use time::OffsetDateTime;
use uplink_proto::network::{FlowStat, FlowTable, MAP_SNAPSHOT_LIMIT, ROLLUP_BUCKET_MS};
use uplink_proto::query::{TimeRange, UnixMs};

use super::client::{Failure, NetworkClient};
use super::grid::Grid;
use super::map::{entry_columns, flow_rows, EntryInputs, MapEntryRow};
use super::Message;
use crate::format::time::{format_clock, LocalOffset};
use crate::format::UNKNOWN;
use crate::kit::empty_state::EmptyState;
use crate::kit::panel::Panel;
use crate::kit::search_field::{matches, SearchField};
use crate::kit::table::{SortDirection, TableKey, TableMessage};
use crate::theme::Palette;

const TABLE_HEIGHT: f32 = 330.0;
/// Pause after the last change of window or hovered point before the query is sent.
const SETTLE_DELAY: Duration = Duration::from_millis(150);
/// Hovered buckets kept so moving back over a point does not query again.
const HOVER_CACHE: usize = 8;
const DAY_MS: i64 = 86_400_000;
const DEFAULT_SORT: &str = "total";

/// Which of the two tables a debounce timer or a reply belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The chart's visible window.
    Range,
    /// The one-minute bucket starting at this time.
    Hover(UnixMs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Load {
    Idle,
    Loading,
    Failed(String),
}

#[derive(Debug)]
struct Table {
    flows: Vec<FlowStat>,
    total_endpoints: u32,
    truncated: bool,
}

impl From<FlowTable> for Table {
    fn from(table: FlowTable) -> Self {
        Self {
            flows: table.flows,
            total_endpoints: table.total_endpoints,
            truncated: table.truncated,
        }
    }
}

struct CachedBucket {
    bucket: UnixMs,
    app: Option<String>,
    table: Arc<Table>,
}

pub struct HistoryEntries {
    grid: Grid<MapEntryRow, Message>,
    filter: String,
    inputs: Option<EntryInputs>,
    rows: Vec<MapEntryRow>,
    shown: usize,
    range: Option<(TimeRange, Arc<Table>)>,
    load: Load,
    range_generation: u64,
    /// The bucket whose table is on screen in place of the range table.
    hovered: Option<(UnixMs, Arc<Table>)>,
    /// The bucket the pointer is over, whether or not its table has arrived.
    wanted: Option<UnixMs>,
    /// The wanted bucket whose query failed; the range table stays on screen.
    hover_failed: Option<UnixMs>,
    hover_generation: u64,
    cache: VecDeque<CachedBucket>,
}

impl std::fmt::Debug for HistoryEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryEntries")
            .field("rows", &self.rows.len())
            .field("load", &self.load)
            .field("hovered", &self.hovered.as_ref().map(|(bucket, _)| bucket))
            .finish_non_exhaustive()
    }
}

impl Default for HistoryEntries {
    fn default() -> Self {
        let mut grid = Grid::new(
            entry_columns::<Message>(true),
            MapEntryRow::key,
            Message::HistoryTable,
            TABLE_HEIGHT,
            "No entries in this range",
        )
        .with_row_context();
        grid.sort_by(DEFAULT_SORT, SortDirection::Descending);
        Self {
            grid,
            filter: String::new(),
            inputs: None,
            rows: Vec::new(),
            shown: 0,
            range: None,
            load: Load::Idle,
            range_generation: 0,
            hovered: None,
            wanted: None,
            hover_failed: None,
            hover_generation: 0,
            cache: VecDeque::new(),
        }
    }
}

/// Start of the one-minute stored bucket holding `ts`.
fn bucket_start(ts: UnixMs) -> UnixMs {
    ts - ts.rem_euclid(ROLLUP_BUCKET_MS)
}

fn settle_after_delay(generation: u64, slot: Slot) -> Task<Message> {
    Task::perform(
        async { tokio::time::sleep(SETTLE_DELAY).await },
        move |()| Message::HistoryEntriesSettled { generation, slot },
    )
}

impl HistoryEntries {
    #[cfg(test)]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.apply_filter();
    }

    pub fn update(&mut self, message: TableMessage) -> Task<Message> {
        self.grid.update(message)
    }

    pub fn navigate(&mut self, key: TableKey) -> Task<Message> {
        self.grid.navigate(key)
    }

    /// The row a table message names, in the order the rows were last set.
    pub fn row_at(&self, row: usize) -> Option<&MapEntryRow> {
        self.grid.row(row)
    }

    /// Re-renders the rows when what they depend on besides the flows changed.
    pub fn set_inputs(&mut self, inputs: EntryInputs) {
        if self.inputs != Some(inputs) {
            self.inputs = Some(inputs);
            self.rebuild();
        }
    }

    /// Whether the table is showing a hovered bucket instead of the chart's window.
    #[cfg(test)]
    fn is_hovering(&self) -> bool {
        self.hovered.is_some()
    }

    /// The chart's window or app changed: forgets the hover and queries the new window once the
    /// changes stop. The old rows stay on screen until the reply arrives.
    pub fn schedule_range(&mut self) -> Task<Message> {
        self.range_generation += 1;
        self.hover_generation += 1;
        self.load = Load::Loading;
        self.wanted = None;
        self.hover_failed = None;
        self.cache.clear();
        if self.hovered.take().is_some() {
            self.rebuild();
        }
        settle_after_delay(self.range_generation, Slot::Range)
    }

    /// The pointer moved to another chart point, or off the chart (`None`), which restores the
    /// range table without a query.
    pub fn on_hover(&mut self, ts: Option<UnixMs>, app: Option<&str>) -> Task<Message> {
        self.hover_generation += 1;
        self.hover_failed = None;
        let Some(ts) = ts else {
            self.wanted = None;
            if self.hovered.take().is_some() {
                self.rebuild();
            }
            return Task::none();
        };
        let bucket = bucket_start(ts);
        self.wanted = Some(bucket);
        if let Some(table) = self.cached(bucket, app) {
            self.hovered = Some((bucket, table));
            self.rebuild();
            return Task::none();
        }
        settle_after_delay(self.hover_generation, Slot::Hover(bucket))
    }

    fn cached(&self, bucket: UnixMs, app: Option<&str>) -> Option<Arc<Table>> {
        self.cache
            .iter()
            .find(|entry| entry.bucket == bucket && entry.app.as_deref() == app)
            .map(|entry| Arc::clone(&entry.table))
    }

    /// The debounce for `slot` elapsed: sends the query unless a newer change superseded it.
    /// `window` is the chart's visible range, `app` the chosen app.
    pub fn on_settled(
        &mut self,
        generation: u64,
        slot: Slot,
        client: &NetworkClient,
        window: Option<TimeRange>,
        app: Option<&str>,
    ) -> Task<Message> {
        let (current, range) = match slot {
            Slot::Range => (self.range_generation, window),
            Slot::Hover(bucket) => (
                self.hover_generation,
                Some(TimeRange::new(bucket, bucket + ROLLUP_BUCKET_MS)),
            ),
        };
        if generation != current {
            return Task::none();
        }
        let Some(range) = range.filter(TimeRange::is_valid) else {
            if slot == Slot::Range {
                self.load = Load::Idle;
            }
            return Task::none();
        };
        Task::perform(
            client
                .clone()
                .flow_table(range, app.map(str::to_owned), MAP_SNAPSHOT_LIMIT),
            move |result| Message::HistoryEntriesLoaded {
                generation,
                slot,
                result,
            },
        )
    }

    pub fn on_loaded(
        &mut self,
        generation: u64,
        slot: Slot,
        result: Result<FlowTable, Failure>,
        app: Option<&str>,
    ) {
        match slot {
            Slot::Range => {
                if generation != self.range_generation {
                    return;
                }
                match result {
                    Ok(table) => {
                        self.load = Load::Idle;
                        self.range = Some((table.range, Arc::new(table.into())));
                    }
                    Err(failure) => self.load = Load::Failed(failure.message()),
                }
                self.rebuild();
            }
            Slot::Hover(bucket) => {
                if generation != self.hover_generation {
                    return;
                }
                // A failed bucket keeps the range table on screen and says so.
                let Ok(table) = result else {
                    if self.wanted == Some(bucket) {
                        self.hover_failed = Some(bucket);
                    }
                    return;
                };
                let table = Arc::new(Table::from(table));
                if self.cache.len() == HOVER_CACHE {
                    self.cache.pop_front();
                }
                self.cache.push_back(CachedBucket {
                    bucket,
                    app: app.map(str::to_owned),
                    table: Arc::clone(&table),
                });
                if self.wanted == Some(bucket) {
                    self.hovered = Some((bucket, table));
                    self.rebuild();
                }
            }
        }
    }

    fn shown_table(&self) -> Option<&Table> {
        match &self.hovered {
            Some((_, table)) => Some(table),
            None => self.range.as_ref().map(|(_, table)| &**table),
        }
    }

    fn rebuild(&mut self) {
        self.rows = match (self.shown_table(), &self.inputs) {
            (Some(table), Some(inputs)) => flow_rows(&table.flows, inputs),
            _ => Vec::new(),
        };
        self.apply_filter();
    }

    fn apply_filter(&mut self) {
        let rows: Vec<MapEntryRow> = self
            .rows
            .iter()
            .filter(|row| matches(&self.filter, &row.search_text()))
            .cloned()
            .collect();
        self.shown = rows.len();
        self.grid.set_rows(rows);
    }

    fn title(&self) -> String {
        match (&self.hovered, &self.range) {
            (Some((bucket, _)), _) => format!("Entries at {}", clock_label(*bucket, false)),
            (None, Some((range, _))) => {
                let dated = range.duration_ms() >= DAY_MS;
                format!(
                    "Entries - {} to {}",
                    clock_label(range.start_unix_ms, dated),
                    clock_label(range.end_unix_ms, dated)
                )
            }
            (None, None) => "Entries".to_owned(),
        }
    }

    fn summary(&self) -> String {
        if self.load == Load::Loading && self.shown_table().is_none() {
            return "Loading...".to_owned();
        }
        let Some(table) = self.shown_table() else {
            return String::new();
        };
        let mut line = if table.truncated {
            format!(
                "Showing {} of {} entries",
                table.flows.len(),
                table.total_endpoints
            )
        } else {
            let n = table.flows.len();
            format!("{n} {}", if n == 1 { "entry" } else { "entries" })
        };
        if !self.filter.trim().is_empty() {
            line.push_str(&format!(
                " - {} of {} rows match",
                self.shown,
                self.rows.len()
            ));
        }
        if self.load == Load::Loading {
            line.push_str(" - updating...");
        }
        if self.hover_failed.is_some() && self.hover_failed == self.wanted {
            line.push_str(" - Could not load this minute");
        }
        line
    }

    pub fn view<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let body: Element<'a, Message> = match (&self.load, self.shown_table()) {
            (Load::Failed(reason), _) if self.hovered.is_none() => {
                EmptyState::new("Entries unavailable")
                    .description(reason.clone())
                    .view(p)
            }
            (_, None) => EmptyState::new("Loading...").view(p),
            (_, Some(_)) if self.shown == 0 && !self.rows.is_empty() => {
                EmptyState::new("No matches")
                    .description("No entry in this range matches the filter.")
                    .view(p)
            }
            (_, Some(_)) => self.grid.view(p),
        };
        let controls = row![
            text(self.summary())
                .size(13)
                .color(p.text_secondary)
                .width(Length::Fill),
            SearchField::new(
                "Filter by app, host, IP or country",
                &self.filter,
                Message::HistoryFilter
            )
            .width(320)
            .view(p),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        Panel::new(column![controls, body].spacing(10))
            .title(self.title())
            .width(Length::Fill)
            .view(p)
    }
}

/// The clock time, preceded by `YYYY-MM-DD` when `dated`, in the machine's local offset.
fn clock_label(ts: UnixMs, dated: bool) -> String {
    let offset = LocalOffset::offset_at(ts);
    match OffsetDateTime::from_unix_timestamp(ts.div_euclid(1000)) {
        Ok(t) => {
            let t = t.to_offset(offset);
            if dated {
                format!(
                    "{:04}-{:02}-{:02} {}",
                    t.year(),
                    u8::from(t.month()),
                    t.day(),
                    format_clock(t, false)
                )
            } else {
                format_clock(t, false)
            }
        }
        Err(_) => UNKNOWN.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::{AppRef, Direction, HostSource, RemoteEndpoint, Transport};

    use super::*;
    use crate::config::NetworkRateUnit;
    use crate::features::network::lib::degraded_labels::NetworkDataAvailability;
    use crate::kit::context_area::ContextTrigger;

    #[test]
    fn clock_label_follows_the_clock_style() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H12);
        assert_eq!(clock_label(14 * 3_600_000, false), "2:00 PM");
        assert_eq!(clock_label(14 * 3_600_000, true), "1970-01-01 2:00 PM");
    }

    fn inputs() -> EntryInputs {
        EntryInputs {
            availability: NetworkDataAvailability {
                byte_counts_available: true,
                all_processes_visible: true,
                byte_counts_label: None,
                visibility_label: None,
            },
            unit: NetworkRateUnit::Bytes,
            geoip_missing: false,
        }
    }

    fn flow(app: &str, ip: &str) -> FlowStat {
        FlowStat {
            app: AppRef {
                app_identity_id: app.into(),
                display_name: app.into(),
                exe_path: None,
                pid: None,
                services: vec![],
                systemd_unit: None,
                system_process: false,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote: RemoteEndpoint::new(ip.parse().expect("ip"), 443, None, HostSource::None),
            bytes_sent: Some(1),
            bytes_recv: Some(2),
            tx_bps: None,
            rx_bps: None,
            connection_count: 1,
            first_seen_unix_ms: 0,
            last_seen_unix_ms: 0,
            idle_secs: None,
        }
    }

    fn table(range: TimeRange, flows: Vec<FlowStat>) -> FlowTable {
        FlowTable {
            range,
            total_endpoints: flows.len() as u32,
            flows,
            truncated: false,
            oldest_unix_ms: None,
        }
    }

    fn entries() -> HistoryEntries {
        let mut entries = HistoryEntries::default();
        entries.set_inputs(inputs());
        entries
    }

    const WINDOW: TimeRange = TimeRange::new(0, 3_600_000);

    fn load_range(entries: &mut HistoryEntries, flows: Vec<FlowStat>) {
        let _ = entries.schedule_range();
        let generation = entries.range_generation;
        entries.on_loaded(generation, Slot::Range, Ok(table(WINDOW, flows)), None);
    }

    fn load_bucket(entries: &mut HistoryEntries, bucket: UnixMs, flows: Vec<FlowStat>) {
        let generation = entries.hover_generation;
        entries.on_loaded(
            generation,
            Slot::Hover(bucket),
            Ok(table(
                TimeRange::new(bucket, bucket + ROLLUP_BUCKET_MS),
                flows,
            )),
            None,
        );
    }

    #[test]
    fn a_new_window_supersedes_the_reply_still_in_flight() {
        let mut entries = entries();
        let _ = entries.schedule_range();
        let stale = entries.range_generation;
        let _ = entries.schedule_range();
        entries.on_loaded(
            stale,
            Slot::Range,
            Ok(table(WINDOW, vec![flow("old", "1.1.1.1")])),
            None,
        );
        assert!(entries.rows.is_empty());
        assert_eq!(entries.load, Load::Loading);

        let current = entries.range_generation;
        entries.on_loaded(
            current,
            Slot::Range,
            Ok(table(WINDOW, vec![flow("new", "2.2.2.2")])),
            None,
        );
        assert_eq!(entries.rows.len(), 1);
        assert_eq!(entries.rows[0].app, "new");
        assert_eq!(entries.load, Load::Idle);
    }

    #[test]
    fn hovering_switches_to_the_bucket_and_leaving_restores_the_range() {
        let mut entries = entries();
        load_range(
            &mut entries,
            vec![flow("a", "1.1.1.1"), flow("b", "2.2.2.2")],
        );
        assert_eq!(entries.rows.len(), 2);

        let _ = entries.on_hover(Some(120_000 + 17), None);
        assert!(!entries.is_hovering(), "nothing changes until the reply");
        load_bucket(&mut entries, 120_000, vec![flow("a", "1.1.1.1")]);
        assert!(entries.is_hovering());
        assert_eq!(entries.rows.len(), 1);
        assert!(entries.title().starts_with("Entries at "));

        let _ = entries.on_hover(None, None);
        assert!(!entries.is_hovering());
        assert_eq!(entries.rows.len(), 2);
        assert!(entries.title().starts_with("Entries - "));
    }

    #[test]
    fn a_failed_hover_is_noted_until_the_pointer_moves() {
        let mut entries = entries();
        load_range(&mut entries, vec![flow("a", "1.1.1.1")]);
        let _ = entries.on_hover(Some(60_000), None);
        let generation = entries.hover_generation;
        entries.on_loaded(
            generation,
            Slot::Hover(60_000),
            Err(Failure::Failed("boom".into())),
            None,
        );
        assert!(!entries.is_hovering());
        assert_eq!(entries.rows.len(), 1);
        assert!(entries.summary().contains("Could not load this minute"));
        let _ = entries.on_hover(Some(120_000), None);
        assert!(!entries.summary().contains("Could not load this minute"));
    }

    #[test]
    fn a_reply_for_a_bucket_the_pointer_left_is_ignored() {
        let mut entries = entries();
        load_range(&mut entries, vec![flow("a", "1.1.1.1")]);
        let _ = entries.on_hover(Some(60_000), None);
        let stale = entries.hover_generation;
        let _ = entries.on_hover(None, None);
        entries.on_loaded(
            stale,
            Slot::Hover(60_000),
            Ok(table(
                TimeRange::new(60_000, 120_000),
                vec![flow("x", "9.9.9.9")],
            )),
            None,
        );
        assert!(!entries.is_hovering());
        assert_eq!(entries.rows[0].app, "a");
    }

    #[test]
    fn a_hovered_bucket_is_served_from_the_cache_the_second_time() {
        let mut entries = entries();
        load_range(&mut entries, vec![flow("a", "1.1.1.1")]);
        let _ = entries.on_hover(Some(60_000), None);
        load_bucket(&mut entries, 60_000, vec![flow("m", "3.3.3.3")]);
        let _ = entries.on_hover(None, None);
        assert!(!entries.is_hovering());

        let _ = entries.on_hover(Some(60_000 + 5), None);
        assert!(entries.is_hovering(), "no reply was needed");
        assert_eq!(entries.rows[0].app, "m");
    }

    #[test]
    fn the_cache_is_per_app_and_is_dropped_with_the_window() {
        let mut entries = entries();
        load_range(&mut entries, vec![flow("a", "1.1.1.1")]);
        let _ = entries.on_hover(Some(0), Some("app-1"));
        let generation = entries.hover_generation;
        entries.on_loaded(
            generation,
            Slot::Hover(0),
            Ok(table(
                TimeRange::new(0, ROLLUP_BUCKET_MS),
                vec![flow("m", "3.3.3.3")],
            )),
            Some("app-1"),
        );
        assert!(entries.cached(0, Some("app-1")).is_some());
        assert!(entries.cached(0, None).is_none());
        let _ = entries.schedule_range();
        assert!(entries.cached(0, Some("app-1")).is_none());
        assert!(!entries.is_hovering());
    }

    #[test]
    fn only_the_newest_bucket_replies_are_kept_to_the_cache_limit() {
        let mut entries = entries();
        load_range(&mut entries, vec![flow("a", "1.1.1.1")]);
        for i in 0..=HOVER_CACHE as i64 {
            let bucket = i * ROLLUP_BUCKET_MS;
            let _ = entries.on_hover(Some(bucket), None);
            load_bucket(&mut entries, bucket, vec![flow("m", "3.3.3.3")]);
        }
        assert_eq!(entries.cache.len(), HOVER_CACHE);
        assert!(entries.cached(0, None).is_none());
    }

    #[test]
    fn the_filter_narrows_the_rows_and_survives_a_switch() {
        let mut entries = entries();
        load_range(
            &mut entries,
            vec![flow("alpha", "1.1.1.1"), flow("beta", "2.2.2.2")],
        );
        entries.set_filter("alpha".into());
        assert_eq!(entries.shown, 1);
        assert!(entries.summary().contains("1 of 2 rows match"));
        let _ = entries.on_hover(None, None);
        assert_eq!(entries.shown, 1);
    }

    #[test]
    fn a_row_context_request_names_the_filtered_row_with_its_targets() {
        let mut entries = entries();
        load_range(
            &mut entries,
            vec![
                flow("alpha", "1.1.1.1"),
                flow("beta", "2.2.2.2"),
                flow("gamma", "3.3.3.3"),
            ],
        );
        entries.set_filter("gamma".into());
        let _ = entries.update(TableMessage::Sort("app"));
        let trigger = ContextTrigger::Pointer(iced::Point::ORIGIN);
        let _ = entries.update(TableMessage::Context { row: 0, trigger });
        let row = entries.row_at(0).unwrap();
        assert_eq!(row.app, "gamma");
        assert_eq!(row.app_target.as_ref().unwrap().display_name, "gamma");
        assert_eq!(row.host_target.as_ref().unwrap().ip.to_string(), "3.3.3.3");
        assert!(entries.row_at(1).is_none());
    }
    #[test]
    fn a_capped_table_reports_how_many_are_shown() {
        let mut entries = entries();
        let _ = entries.schedule_range();
        let generation = entries.range_generation;
        let mut capped = table(WINDOW, vec![flow("a", "1.1.1.1")]);
        capped.total_endpoints = 5000;
        capped.truncated = true;
        entries.on_loaded(generation, Slot::Range, Ok(capped), None);
        assert_eq!(entries.summary(), "Showing 1 of 5000 entries");
    }

    #[test]
    fn a_failed_range_reply_is_reported_and_a_failed_bucket_is_not() {
        let mut entries = entries();
        let _ = entries.schedule_range();
        let generation = entries.range_generation;
        entries.on_loaded(
            generation,
            Slot::Range,
            Err(Failure::Failed("x".into())),
            None,
        );
        assert!(matches!(entries.load, Load::Failed(_)));

        load_range(&mut entries, vec![flow("a", "1.1.1.1")]);
        let _ = entries.on_hover(Some(0), None);
        let generation = entries.hover_generation;
        entries.on_loaded(
            generation,
            Slot::Hover(0),
            Err(Failure::Failed("x".into())),
            None,
        );
        assert!(!entries.is_hovering());
        assert_eq!(entries.rows.len(), 1);
    }

    #[test]
    fn buckets_start_on_the_minute() {
        assert_eq!(bucket_start(120_017), 120_000);
        assert_eq!(bucket_start(-1), -ROLLUP_BUCKET_MS);
    }
}
