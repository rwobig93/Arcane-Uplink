//! Inventory tab state: the loaded packages, their filters and the virtualised table rows.

use std::cmp::Ordering;

use iced::widget::text::Wrapping;
use iced::widget::{container, row, text};
use iced::{Alignment, Background, Border, Element, Task, Theme};
use uplink_proto::installs::{PackageRecord, PackageSourceKind};

use super::lib::calendar::{date_key, display_offset, parse_day_start, DAY_MS};
use super::lib::distinct_sources::distinct_source_kinds;
use super::lib::inventory_export::inventory_export_table;
use super::lib::inventory_filter::{
    effective_install_date, filter_inventory, InventoryDateRange, InventoryFilters,
};
use super::lib::size::size_cell;
use super::lib::source_labels::{source_key, source_label};
use super::Message;
use crate::format::{ExportTable, UNKNOWN};
use crate::kit::ellipsis::Ellipsis;
use crate::kit::table::{Column, Outcome, SortDirection, TableKey, TableMessage, TableState};
use crate::shell::selection::position_of_name;
use crate::theme::color::with_alpha;
use crate::theme::style::alpha;

/// One display row of the inventory table; every cell is preformatted once.
#[derive(Debug, Clone)]
pub struct InventoryRow {
    name: String,
    version: String,
    publisher: String,
    source: String,
    installed: Option<i64>,
    installed_text: String,
    installed_is_first_noticed: bool,
    updated: Option<i64>,
    updated_text: String,
    size: Option<u64>,
    size_text: String,
}

impl InventoryRow {
    fn new(record: &PackageRecord) -> Self {
        let date = |ms: Option<i64>, missing: &str| {
            ms.map_or_else(|| missing.to_owned(), |ms| date_key(ms, display_offset()))
        };
        let install = effective_install_date(record);
        // Falls back to the install time when no update is known.
        let updated = record.last_updated_unix_ms.or(record.installed_at_unix_ms);
        Self {
            name: record.name.clone(),
            version: record.version.clone().unwrap_or_else(|| UNKNOWN.into()),
            publisher: record.publisher.clone().unwrap_or_else(|| UNKNOWN.into()),
            source: source_label(&record.source).to_owned(),
            installed: install.map(|(ms, _)| ms),
            installed_text: date(install.map(|(ms, _)| ms), UNKNOWN),
            installed_is_first_noticed: install.is_some_and(|(_, noticed)| noticed),
            updated,
            updated_text: date(updated, "-"),
            size: record.size_bytes,
            size_text: size_cell(record),
        }
    }
}

/// Strength of the secondary note beside a cell value; cells have no palette to take a muted text colour from.
const NOTE_TEXT_ALPHA: f32 = 0.55;
/// Width kept for the "first noticed" note and its gap.
const FIRST_NOTICED_ROOM: f32 = 76.0;

fn cell<'a>(content: &'a str) -> Element<'a, Message> {
    Ellipsis::new(content, 13.0).view()
}

fn source_cell(row: &InventoryRow) -> Element<'_, Message> {
    container(
        text(row.source.as_str())
            .size(11)
            .wrapping(Wrapping::None)
            .style(|theme: &Theme| text::Style {
                color: Some(theme.palette().text),
            }),
    )
    .padding([1, 8])
    .style(|theme: &Theme| {
        let color = theme.palette().text;
        container::Style {
            background: Some(Background::Color(with_alpha(color, alpha::TINT_FILL))),
            border: Border {
                color: with_alpha(color, alpha::TINT_BORDER),
                width: 1.0,
                radius: 9.0.into(),
            },
            ..Default::default()
        }
    })
    .into()
}

fn by_text(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

fn name_cell(row: &InventoryRow) -> Element<'_, Message> {
    cell(&row.name)
}

fn version_cell(row: &InventoryRow) -> Element<'_, Message> {
    cell(&row.version)
}

fn publisher_cell(row: &InventoryRow) -> Element<'_, Message> {
    cell(&row.publisher)
}

fn installed_cell(row: &InventoryRow) -> Element<'_, Message> {
    if !row.installed_is_first_noticed {
        return cell(&row.installed_text);
    }
    row![
        Ellipsis::new(row.installed_text.as_str(), 13.0)
            .reserve(FIRST_NOTICED_ROOM)
            .view(),
        text("first noticed")
            .size(10)
            .wrapping(Wrapping::None)
            .style(|theme: &Theme| text::Style {
                color: Some(with_alpha(theme.palette().text, NOTE_TEXT_ALPHA)),
            }),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .into()
}

fn updated_cell(row: &InventoryRow) -> Element<'_, Message> {
    cell(&row.updated_text)
}

fn size_text_cell(row: &InventoryRow) -> Element<'_, Message> {
    cell(&row.size_text)
}

fn columns() -> Vec<Column<InventoryRow, Message>> {
    vec![
        Column::new("name", "Name", name_cell)
            .fill(3)
            .sortable(|a, b| by_text(&a.name, &b.name)),
        Column::new("version", "Version", version_cell)
            .fill(2)
            .sortable(|a, b| by_text(&a.version, &b.version)),
        Column::new("publisher", "Publisher", publisher_cell)
            .fill(2)
            .sortable(|a, b| by_text(&a.publisher, &b.publisher)),
        Column::new("source", "Source", source_cell)
            .fill(2)
            .sortable(|a, b| by_text(&a.source, &b.source)),
        Column::new("installed_at", "Install date", installed_cell)
            .fixed(170.0)
            .sortable(|a, b| a.installed.cmp(&b.installed)),
        Column::new("last_updated", "Last updated", updated_cell)
            .fixed(110.0)
            .sortable(|a, b| a.updated.cmp(&b.updated)),
        Column::new("size", "Size", size_text_cell)
            .fixed(100.0)
            .sortable(|a, b| a.size.cmp(&b.size)),
    ]
}

pub struct InventoryState {
    records: Vec<PackageRecord>,
    filters: InventoryFilters,
    date_from: String,
    date_to: String,
    source_options: Vec<PackageSourceKind>,
    /// Indices into `records` of the rows currently shown.
    shown: Vec<usize>,
    rows: Vec<InventoryRow>,
    columns: Vec<Column<InventoryRow, Message>>,
    table: TableState,
}

impl std::fmt::Debug for InventoryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InventoryState")
            .field("records", &self.records.len())
            .field("shown", &self.shown.len())
            .finish_non_exhaustive()
    }
}

impl InventoryState {
    pub fn new() -> Self {
        let mut table = TableState::default();
        // Newest-updated first.
        table.set_sort(Some(("last_updated", SortDirection::Descending)));
        table.set_row_context(true);
        Self {
            records: Vec::new(),
            filters: InventoryFilters::default(),
            date_from: String::new(),
            date_to: String::new(),
            source_options: Vec::new(),
            shown: Vec::new(),
            rows: Vec::new(),
            columns: columns(),
            table,
        }
    }

    pub fn set_records(&mut self, records: Vec<PackageRecord>) {
        self.records = records;
        // Offered from the whole inventory so picking one source does not shrink the list.
        self.source_options = distinct_source_kinds(&self.records);
        self.rebuild();
    }

    pub fn total(&self) -> usize {
        self.records.len()
    }

    pub fn shown(&self) -> usize {
        self.shown.len()
    }

    pub fn filters(&self) -> &InventoryFilters {
        &self.filters
    }

    pub fn date_from(&self) -> &str {
        &self.date_from
    }

    pub fn date_to(&self) -> &str {
        &self.date_to
    }

    pub fn rows(&self) -> &[InventoryRow] {
        &self.rows
    }

    pub fn columns(&self) -> &[Column<InventoryRow, Message>] {
        &self.columns
    }

    pub fn table(&self) -> &TableState {
        &self.table
    }

    /// Source choices: those present in the inventory, plus any selected source that has since
    /// dropped out so its active filter stays visible and removable.
    pub fn source_choices(&self) -> Vec<PackageSourceKind> {
        let present: std::collections::HashSet<_> =
            self.source_options.iter().map(source_key).collect();
        let mut choices = self.source_options.clone();
        choices.extend(
            self.filters
                .sources
                .iter()
                .filter(|source| !present.contains(&source_key(source)))
                .cloned(),
        );
        choices
    }

    pub fn is_selected(&self, source: &PackageSourceKind) -> bool {
        let key = source_key(source);
        self.filters.sources.iter().any(|s| source_key(s) == key)
    }

    pub fn set_search(&mut self, search: String) {
        self.filters.search = search;
        self.rebuild();
    }

    pub fn toggle_source(&mut self, source: PackageSourceKind) {
        let key = source_key(&source);
        match self
            .filters
            .sources
            .iter()
            .position(|s| source_key(s) == key)
        {
            Some(index) => {
                self.filters.sources.remove(index);
            }
            None => self.filters.sources.push(source),
        }
        self.rebuild();
    }

    pub fn set_date_from(&mut self, input: String) {
        self.date_from = input;
        self.sync_dates();
    }

    pub fn set_date_to(&mut self, input: String) {
        self.date_to = input;
        self.sync_dates();
    }

    pub fn clear_filters(&mut self) {
        self.filters = InventoryFilters::default();
        self.date_from.clear();
        self.date_to.clear();
        self.rebuild();
    }

    /// The start bound is the start of the "from" day and the end bound the last millisecond of
    /// the "to" day, so both named days are included. Unparseable input leaves that bound open.
    fn sync_dates(&mut self) {
        self.filters.date_range = InventoryDateRange {
            start: parse_day_start(&self.date_from, display_offset()),
            end: parse_day_start(&self.date_to, display_offset()).map(|start| start + DAY_MS - 1),
        };
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let by_ptr: std::collections::HashMap<*const PackageRecord, usize> = self
            .records
            .iter()
            .enumerate()
            .map(|(i, r)| (std::ptr::from_ref(r), i))
            .collect();
        let filtered = filter_inventory(&self.records, &self.filters);
        self.shown = filtered
            .iter()
            .map(|r| by_ptr[&std::ptr::from_ref(*r)])
            .collect();
        self.rows = filtered.into_iter().map(InventoryRow::new).collect();
        self.table.select(None);
        self.table.apply(&self.rows, &self.columns);
    }

    /// The package shown at table index `row`, which follows the display order of the rows.
    pub fn record_at_row(&self, row: usize) -> Option<&PackageRecord> {
        self.shown.get(row).and_then(|&i| self.records.get(i))
    }

    /// The table row of the package called `name`, matched ignoring case, exact before prefix.
    pub fn row_named(&self, name: &str) -> Option<usize> {
        position_of_name(
            self.shown.iter().map(|&i| self.records[i].name.as_str()),
            name,
        )
    }

    /// Key of the package whose application identity is `app_identity_id`.
    pub fn package_for_app(&self, app_identity_id: &str) -> Option<&str> {
        self.records
            .iter()
            .find(|r| r.app_identity_id.as_deref() == Some(app_identity_id))
            .map(|r| r.key.0.as_str())
    }

    pub fn update_table(&mut self, message: TableMessage) -> Outcome {
        self.table.update(message, &self.rows, &self.columns)
    }

    pub fn navigate(&mut self, key: TableKey) -> (Outcome, Task<Message>) {
        let outcome = self.table.navigate(key);
        (outcome, self.table.scroll_task())
    }

    pub fn scroll_task(&mut self) -> Task<Message> {
        self.table.scroll_task()
    }

    /// Export of exactly the rows shown, so it always reflects the active filters.
    pub fn export_table(&self) -> ExportTable {
        inventory_export_table(self.shown.iter().map(|&i| &self.records[i]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::package;

    fn records() -> Vec<PackageRecord> {
        let mk = |name: &str, source: PackageSourceKind, installed: Option<i64>| PackageRecord {
            source,
            installed_at_unix_ms: installed,
            ..package(name)
        };
        vec![
            mk("Alpha", PackageSourceKind::Winget, Some(1_000)),
            mk("Beta", PackageSourceKind::Dpkg, Some(5_000)),
            mk("Gamma", PackageSourceKind::Flatpak, None),
        ]
    }

    #[test]
    fn rows_follow_the_filters_and_exports_match() {
        let mut state = InventoryState::new();
        state.set_records(records());
        assert_eq!((state.shown(), state.total()), (3, 3));

        state.set_search("beta".into());
        assert_eq!(state.shown(), 1);
        assert_eq!(state.export_table().rows.len(), 1);

        state.clear_filters();
        state.toggle_source(PackageSourceKind::Flatpak);
        assert_eq!(state.shown(), 1);
        assert!(state.is_selected(&PackageSourceKind::Flatpak));
        state.toggle_source(PackageSourceKind::Flatpak);
        assert_eq!(state.shown(), 3);
    }

    #[test]
    fn a_row_maps_to_its_record_after_a_filter_and_a_sort() {
        let mut state = InventoryState::new();
        state.set_records(records());
        assert!(state.record_at_row(3).is_none());

        // Default order is newest-updated first, so the first displayed row is not source row 0.
        let _ = state.navigate(TableKey::Down);
        let (outcome, _) = state.navigate(TableKey::Enter);
        let Outcome::Activated(row) = outcome else {
            panic!("expected an activation, got {outcome:?}");
        };
        assert_eq!(state.record_at_row(row).unwrap().name, "Beta");
        assert_eq!(state.record_at_row(0).unwrap().name, "Alpha");

        state.set_search("gamma".into());
        assert_eq!(state.record_at_row(0).unwrap().name, "Gamma");
        assert!(state.record_at_row(1).is_none());
    }

    #[test]
    fn date_bounds_include_the_named_days() {
        let mut state = InventoryState::new();
        let day = |d: u8| parse_day_start(&format!("2026-09-{d:02}"), display_offset()).unwrap();
        let mut recs = records();
        recs[0].installed_at_unix_ms = Some(day(10) + 5 * 3_600_000);
        recs[1].installed_at_unix_ms = Some(day(12));
        state.set_records(recs);

        state.set_date_from("2026-09-10".into());
        state.set_date_to("2026-09-10".into());
        assert_eq!(state.shown(), 1);

        state.set_date_to("garbage".into());
        assert_eq!(state.shown(), 2, "an invalid bound leaves the end open");
    }

    #[test]
    fn a_selected_source_missing_from_the_inventory_stays_listed() {
        let mut state = InventoryState::new();
        state.set_records(records());
        state.toggle_source(PackageSourceKind::Snap);
        assert!(state.source_choices().contains(&PackageSourceKind::Snap));
        assert_eq!(state.shown(), 0);
    }

    #[test]
    fn unknown_values_render_as_dashes_or_unknown() {
        let row = InventoryRow::new(&package("x"));
        assert_eq!(row.installed_text, "unknown");
        assert!(!row.installed_is_first_noticed);
        assert_eq!(row.updated_text, "-");
        assert_eq!(row.size_text, "-");
    }

    #[test]
    fn first_noticed_stands_in_for_a_missing_install_date() {
        let dated = InventoryRow::new(&PackageRecord {
            installed_at_unix_ms: Some(1_700_000_000_000),
            first_noticed_unix_ms: Some(1_800_000_000_000),
            ..package("a")
        });
        assert!(!dated.installed_is_first_noticed);
        assert_eq!(dated.installed, Some(1_700_000_000_000));

        let noticed = InventoryRow::new(&PackageRecord {
            first_noticed_unix_ms: Some(1_800_000_000_000),
            ..package("b")
        });
        assert!(noticed.installed_is_first_noticed);
        assert_ne!(noticed.installed_text, "unknown");
        assert_eq!(noticed.installed, Some(1_800_000_000_000));
    }
}
