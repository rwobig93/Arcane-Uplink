//! Reliability tab state: the loaded records, their filters and the table rows.

use std::cmp::Ordering;

use iced::widget::text;
use iced::widget::text::Wrapping;
use iced::{Element, Task};
use uplink_proto::installs::{
    InstallsCapabilities, PackageSourceKind, ReliabilityEvent, ReliabilityKind, SourceAvailability,
};

use super::lib::calendar::{display_offset, format_date_clock};
use super::lib::reliability_export::reliability_export_table;
use super::lib::reliability_labels::{reliability_kind_label, RELIABILITY_KINDS};
use super::Message;
use crate::format::ExportTable;
use crate::kit::range_picker::TimeRangePreset;
use crate::kit::search_field;
use crate::kit::table::{Column, Outcome, SortDirection, TableKey, TableMessage, TableState};
use crate::shell::selection::position_of_name;

pub const DEFAULT_PRESET: TimeRangePreset = TimeRangePreset::ThirtyDays;

/// One display row of the reliability table; every cell is preformatted once.
#[derive(Debug, Clone)]
pub struct ReliabilityRow {
    time_ms: i64,
    time: String,
    kind: &'static str,
    app: String,
    source: String,
    summary: String,
}

impl ReliabilityRow {
    fn new(event: &ReliabilityEvent) -> Self {
        Self {
            time_ms: event.ts_unix_ms,
            time: format_date_clock(event.ts_unix_ms, display_offset()),
            kind: reliability_kind_label(event.kind),
            app: event.app_name.clone(),
            source: event.provider.clone(),
            summary: summary(event),
        }
    }
}

/// The message's first line, else the first troubleshooting detail.
fn summary(event: &ReliabilityEvent) -> String {
    let message = event
        .message
        .as_deref()
        .and_then(|m| m.lines().map(str::trim).find(|l| !l.is_empty()));
    match message {
        Some(line) => line.to_owned(),
        None => event
            .details
            .iter()
            .next()
            .map_or_else(|| "-".to_owned(), |(k, v)| format!("{k}: {v}")),
    }
}

fn cell<'a>(content: &'a str) -> Element<'a, Message> {
    text(content).size(13).wrapping(Wrapping::None).into()
}

fn by_text(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

fn time_cell(row: &ReliabilityRow) -> Element<'_, Message> {
    cell(&row.time)
}

fn kind_cell(row: &ReliabilityRow) -> Element<'_, Message> {
    cell(row.kind)
}

fn app_cell(row: &ReliabilityRow) -> Element<'_, Message> {
    cell(&row.app)
}

fn source_cell(row: &ReliabilityRow) -> Element<'_, Message> {
    cell(&row.source)
}

fn summary_cell(row: &ReliabilityRow) -> Element<'_, Message> {
    cell(&row.summary)
}

fn columns() -> Vec<Column<ReliabilityRow, Message>> {
    vec![
        Column::new("time", "Time", time_cell)
            .fixed(170.0)
            .sortable(|a, b| a.time_ms.cmp(&b.time_ms)),
        Column::new("kind", "Kind", kind_cell)
            .fixed(150.0)
            .sortable(|a, b| by_text(a.kind, b.kind)),
        Column::new("app", "Application", app_cell)
            .fill(2)
            .sortable(|a, b| by_text(&a.app, &b.app)),
        Column::new("source", "Source", source_cell)
            .fill(2)
            .sortable(|a, b| by_text(&a.source, &b.source)),
        Column::new("summary", "Summary", summary_cell).fill(4),
    ]
}

/// Whether a record matches the search terms in its application, provider, message or any
/// detail key or value.
fn matches_search(query: &str, event: &ReliabilityEvent) -> bool {
    let mut haystack = format!(
        "{} {} {}",
        event.app_name,
        event.provider,
        event.message.as_deref().unwrap_or_default()
    );
    for (key, value) in &event.details {
        haystack.push(' ');
        haystack.push_str(key);
        haystack.push(' ');
        haystack.push_str(value);
    }
    search_field::matches(query, &haystack)
}

pub struct ReliabilityState {
    preset: TimeRangePreset,
    /// Every loaded record, newest first.
    events: Vec<ReliabilityEvent>,
    selected_kinds: Vec<ReliabilityKind>,
    search: String,
    /// Indices into `events` of the rows currently shown, in row order.
    shown: Vec<usize>,
    rows: Vec<ReliabilityRow>,
    columns: Vec<Column<ReliabilityRow, Message>>,
    table: TableState,
}

impl std::fmt::Debug for ReliabilityState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReliabilityState")
            .field("events", &self.events.len())
            .field("shown", &self.shown.len())
            .finish_non_exhaustive()
    }
}

impl ReliabilityState {
    pub fn new() -> Self {
        let mut table = TableState::default();
        table.set_sort(Some(("time", SortDirection::Descending)));
        table.set_row_context(true);
        Self {
            preset: DEFAULT_PRESET,
            events: Vec::new(),
            selected_kinds: Vec::new(),
            search: String::new(),
            shown: Vec::new(),
            rows: Vec::new(),
            columns: columns(),
            table,
        }
    }

    pub fn preset(&self) -> TimeRangePreset {
        self.preset
    }

    pub fn set_preset(&mut self, preset: TimeRangePreset) {
        self.preset = preset;
    }

    pub fn set_events(&mut self, mut events: Vec<ReliabilityEvent>) {
        events.sort_by_key(|e| std::cmp::Reverse(e.ts_unix_ms));
        self.events = events;
        self.rebuild();
    }

    pub fn total(&self) -> usize {
        self.events.len()
    }

    pub fn shown(&self) -> usize {
        self.shown.len()
    }

    pub fn search(&self) -> &str {
        &self.search
    }

    pub fn rows(&self) -> &[ReliabilityRow] {
        &self.rows
    }

    pub fn columns(&self) -> &[Column<ReliabilityRow, Message>] {
        &self.columns
    }

    pub fn table(&self) -> &TableState {
        &self.table
    }

    /// Kinds present in the loaded records, plus any selected kind that has since dropped out so
    /// its active filter stays visible and removable.
    pub fn kind_choices(&self) -> Vec<ReliabilityKind> {
        RELIABILITY_KINDS
            .into_iter()
            .filter(|kind| {
                self.is_selected(*kind) || self.events.iter().any(|event| event.kind == *kind)
            })
            .collect()
    }

    pub fn is_selected(&self, kind: ReliabilityKind) -> bool {
        self.selected_kinds.contains(&kind)
    }

    pub fn toggle_kind(&mut self, kind: ReliabilityKind) {
        match self.selected_kinds.iter().position(|k| *k == kind) {
            Some(index) => {
                self.selected_kinds.remove(index);
            }
            None => self.selected_kinds.push(kind),
        }
        self.rebuild();
    }

    pub fn set_search(&mut self, search: String) {
        self.search = search;
        self.rebuild();
    }

    /// The table row of the first record of the application called `name`.
    pub fn row_for_app(&self, name: &str) -> Option<usize> {
        position_of_name(
            self.shown.iter().map(|&i| self.events[i].app_name.as_str()),
            name,
        )
    }

    /// The record behind a table row index.
    pub fn event_at_row(&self, row: usize) -> Option<&ReliabilityEvent> {
        self.shown.get(row).and_then(|&i| self.events.get(i))
    }

    fn rebuild(&mut self) {
        self.shown = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, event)| {
                (self.selected_kinds.is_empty() || self.selected_kinds.contains(&event.kind))
                    && matches_search(&self.search, event)
            })
            .map(|(i, _)| i)
            .collect();
        self.rows = self
            .shown
            .iter()
            .map(|&i| ReliabilityRow::new(&self.events[i]))
            .collect();
        self.table.select(None);
        self.table.apply(&self.rows, &self.columns);
    }

    /// Formats the time cells again after the zone or clock style changed; the order and the
    /// selection stay as they are.
    pub fn refresh_time_settings(&mut self) {
        for (row, &i) in self.rows.iter_mut().zip(&self.shown) {
            row.time = format_date_clock(self.events[i].ts_unix_ms, display_offset());
        }
    }

    pub fn update_table(&mut self, message: TableMessage) -> Outcome {
        self.table.update(message, &self.rows, &self.columns)
    }

    pub fn navigate(&mut self, key: TableKey) -> Outcome {
        self.table.navigate(key)
    }

    pub fn scroll_task(&mut self) -> Task<Message> {
        self.table.scroll_task()
    }

    /// Export of exactly the rows shown, in table order of the underlying records.
    pub fn export_table(&self) -> ExportTable {
        reliability_export_table(self.shown.iter().map(|&i| &self.events[i]))
    }
}

/// Why no reliability source can be read, built from the reasons the agent reports.
pub fn unavailable_description(capabilities: Option<&InstallsCapabilities>) -> String {
    let reasons: Vec<&str> = capabilities
        .into_iter()
        .flat_map(|c| &c.sources)
        .filter(|status| {
            matches!(&status.source, PackageSourceKind::Other(key) if key.starts_with("reliability"))
        })
        .filter_map(|status| match &status.availability {
            SourceAvailability::Unavailable { reason } | SourceAvailability::Degraded { reason } => {
                Some(reason.as_str())
            }
            SourceAvailability::Available => None,
        })
        .collect();
    if reasons.is_empty() {
        "This device does not expose crash, failure or system problem records to the agent.".into()
    } else {
        reasons.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uplink_proto::installs::SourceStatus;

    use super::*;
    use crate::features::installs::lib::fixtures::reliability;

    fn record(kind: ReliabilityKind, app: &str, ts: i64) -> ReliabilityEvent {
        ReliabilityEvent {
            kind,
            app_name: app.into(),
            ..reliability(ts)
        }
    }

    fn loaded() -> ReliabilityState {
        let mut state = ReliabilityState::new();
        let mut disk = record(ReliabilityKind::DiskError, "Disk", 2_000);
        disk.details = BTreeMap::from([("Device".into(), "\\Device\\Harddisk1".into())]);
        state.set_events(vec![
            record(ReliabilityKind::Crash, "Alpha", 1_000),
            disk,
            record(ReliabilityKind::Hang, "Beta", 3_000),
        ]);
        state
    }

    #[test]
    fn time_cells_follow_the_clock_style_after_a_refresh() {
        use crate::format::time::ClockStyle;
        ClockStyle::apply(ClockStyle::H24);
        let mut state = loaded();
        let before = state.rows()[0].time.clone();
        ClockStyle::apply(ClockStyle::H12);
        assert_eq!(state.rows()[0].time, before);
        state.refresh_time_settings();
        assert_ne!(state.rows()[0].time, before);
        assert!(state.rows()[0].time.ends_with("M"));
    }

    #[test]
    fn records_are_listed_newest_first() {
        let state = loaded();
        assert_eq!(state.total(), 3);
        let apps: Vec<_> = state.rows().iter().map(|r| r.app.as_str()).collect();
        assert_eq!(apps, ["Beta", "Disk", "Alpha"]);
    }

    #[test]
    fn a_kind_chip_filters_and_toggles_off() {
        let mut state = loaded();
        state.toggle_kind(ReliabilityKind::Hang);
        assert_eq!(state.shown(), 1);
        assert!(state.is_selected(ReliabilityKind::Hang));
        state.toggle_kind(ReliabilityKind::Hang);
        assert_eq!(state.shown(), 3);
    }

    #[test]
    fn search_matches_a_detail_value() {
        let mut state = loaded();
        state.set_search("harddisk1".into());
        assert_eq!(state.shown(), 1);
        assert_eq!(state.event_at_row(0).unwrap().app_name, "Disk");
    }

    #[test]
    fn row_index_maps_to_the_record_after_filtering() {
        let mut state = loaded();
        state.toggle_kind(ReliabilityKind::Crash);
        state.toggle_kind(ReliabilityKind::Hang);
        assert_eq!(state.shown(), 2);
        assert_eq!(state.event_at_row(0).unwrap().app_name, "Beta");
        assert_eq!(state.event_at_row(1).unwrap().app_name, "Alpha");
        assert!(state.event_at_row(2).is_none());
        assert_eq!(state.export_table().rows.len(), 2);
    }

    #[test]
    fn kind_choices_list_only_present_kinds_and_keep_selected_ones() {
        let mut state = loaded();
        assert_eq!(
            state.kind_choices(),
            [
                ReliabilityKind::Crash,
                ReliabilityKind::Hang,
                ReliabilityKind::DiskError
            ]
        );
        state.toggle_kind(ReliabilityKind::OutOfMemory);
        assert!(state.kind_choices().contains(&ReliabilityKind::OutOfMemory));
    }

    #[test]
    fn the_summary_prefers_the_message_then_the_first_detail() {
        let mut event = reliability(0);
        assert_eq!(summary(&event), "-");
        event.details = BTreeMap::from([("Unit".into(), "a.service".into())]);
        assert_eq!(summary(&event), "Unit: a.service");
        event.message = Some("\n first line\nsecond".into());
        assert_eq!(summary(&event), "first line");
    }

    #[test]
    fn the_unavailable_text_uses_source_reasons() {
        let capabilities = InstallsCapabilities {
            sources: vec![
                SourceStatus {
                    source: PackageSourceKind::Other("reliability".into()),
                    availability: SourceAvailability::Unavailable {
                        reason: "Application event log is not readable".into(),
                    },
                    live_changes: false,
                },
                SourceStatus {
                    source: PackageSourceKind::Dpkg,
                    availability: SourceAvailability::Unavailable {
                        reason: "dpkg missing".into(),
                    },
                    live_changes: false,
                },
            ],
            ..Default::default()
        };
        let text = unavailable_description(Some(&capabilities));
        assert!(text.contains("Application event log"));
        assert!(!text.contains("dpkg"));
        assert!(!unavailable_description(None).is_empty());
    }
}
