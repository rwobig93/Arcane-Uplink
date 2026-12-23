//! Column set of the memory table.

use iced::widget::text;
use iced::Element;

use super::model::MemoryRow;
use super::sort::{by_category, by_memory, by_name, by_processes};
use super::Message;
use crate::format::units::format_size;
use crate::format::UNKNOWN;
use crate::kit::table::Column;

const CELL_TEXT: f32 = 13.0;

/// Id of the column the table starts sorted by, largest first.
pub const MEMORY_COLUMN: &str = "memory";

fn name_cell(row: &MemoryRow) -> Element<'_, Message> {
    text(row.name.as_str()).size(CELL_TEXT).into()
}

fn category_cell(row: &MemoryRow) -> Element<'_, Message> {
    text(row.category.label()).size(CELL_TEXT).into()
}

fn memory_cell(row: &MemoryRow) -> Element<'_, Message> {
    text(format_size(Some(row.bytes))).size(CELL_TEXT).into()
}

fn share_cell(row: &MemoryRow) -> Element<'_, Message> {
    text(format!("{:.1}%", row.share() * 100.0))
        .size(CELL_TEXT)
        .into()
}

fn processes_cell(row: &MemoryRow) -> Element<'_, Message> {
    text(
        row.processes
            .map_or_else(|| UNKNOWN.to_owned(), |count| count.to_string()),
    )
    .size(CELL_TEXT)
    .into()
}

pub fn columns() -> Vec<Column<MemoryRow, Message>> {
    let processes = Column::new("processes", "Processes", processes_cell)
        .fixed(100.0)
        .sortable_unknown_last(|row| row.processes.is_none(), by_processes);
    vec![
        Column::new("name", "Name", name_cell)
            .fill(3)
            .sortable(by_name),
        Column::new("category", "Category", category_cell)
            .fixed(160.0)
            .sortable(by_category),
        Column::new(MEMORY_COLUMN, "Memory", memory_cell)
            .fixed(110.0)
            .sortable(by_memory),
        Column::new("share", "% of total", share_cell)
            .fixed(110.0)
            .sortable(by_memory),
        processes,
    ]
}
