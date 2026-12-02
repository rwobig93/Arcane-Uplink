//! Row model and column set of the process table.

use std::cmp::Ordering;

use iced::widget::text;
use iced::Element;
use uplink_proto::resources::ProcessStats;

use super::Message;
use crate::format::units::format_size;
use crate::format::UNKNOWN;
use crate::kit::table::{Column, TreeInfo};

const CELL_TEXT: f32 = 13.0;

/// One displayed process plus where it sits in the tree (flat rows are all depth zero).
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRow {
    pub stats: ProcessStats,
    pub tree: TreeInfo,
}

impl ProcessRow {
    pub fn flat(stats: ProcessStats) -> Self {
        Self {
            stats,
            tree: TreeInfo {
                depth: 0,
                has_children: false,
                expanded: false,
            },
        }
    }
}

pub fn tree_info(row: &ProcessRow) -> TreeInfo {
    row.tree
}

fn cell(value: String) -> Element<'static, Message> {
    text(value).size(CELL_TEXT).into()
}

fn rate(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() => format!("{}/s", format_size(Some(v.max(0.0) as u64))),
        _ => UNKNOWN.to_owned(),
    }
}

fn percent(value: Option<f64>) -> String {
    value
        .filter(|v| v.is_finite())
        .map_or_else(|| UNKNOWN.to_owned(), |v| format!("{v:.1}%"))
}

fn name_cell(row: &ProcessRow) -> Element<'_, Message> {
    text(row.stats.name.as_str()).size(CELL_TEXT).into()
}

fn pid_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(row.stats.pid.to_string())
}

fn cpu_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(percent(Some(row.stats.cpu_pct)))
}

fn memory_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(format_size(Some(row.stats.memory_bytes)))
}

fn disk_read_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(rate(row.stats.disk_read_bps))
}

fn disk_write_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(rate(row.stats.disk_write_bps))
}

fn gpu_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(percent(row.stats.gpu_pct))
}

fn by_name(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    a.stats
        .name
        .to_lowercase()
        .cmp(&b.stats.name.to_lowercase())
}

fn by_pid(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    a.stats.pid.cmp(&b.stats.pid)
}

fn by_cpu(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    a.stats.cpu_pct.total_cmp(&b.stats.cpu_pct)
}

fn by_memory(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    a.stats.memory_bytes.cmp(&b.stats.memory_bytes)
}

/// Unknown readings order before every known one.
fn by_optional(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

fn by_disk_read(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    by_optional(a.stats.disk_read_bps, b.stats.disk_read_bps)
}

fn by_disk_write(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    by_optional(a.stats.disk_write_bps, b.stats.disk_write_bps)
}

fn by_gpu(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    by_optional(a.stats.gpu_pct, b.stats.gpu_pct)
}

type Columns = Vec<Column<ProcessRow, Message>>;

fn base(sortable: bool) -> Columns {
    let mut columns = vec![
        Column::new("name", "Name", name_cell).fill(3),
        Column::new("pid", "PID", pid_cell).fixed(80.0),
        Column::new("cpu", "CPU", cpu_cell).fixed(80.0),
        Column::new("memory", "Memory", memory_cell).fixed(110.0),
        Column::new("disk_read", "Disk read", disk_read_cell).fixed(120.0),
        Column::new("disk_write", "Disk write", disk_write_cell).fixed(120.0),
        Column::new("gpu", "GPU", gpu_cell).fixed(80.0),
    ];
    if sortable {
        let compare: [fn(&ProcessRow, &ProcessRow) -> Ordering; 7] = [
            by_name,
            by_pid,
            by_cpu,
            by_memory,
            by_disk_read,
            by_disk_write,
            by_gpu,
        ];
        columns = columns
            .into_iter()
            .zip(compare)
            .map(|(column, compare)| column.sortable(compare))
            .collect();
    }
    columns
}

/// Flat view: every column sorts from its header.
pub fn flat_columns() -> Columns {
    base(true)
}

/// Tree view: siblings are ordered before flattening, so headers do not sort.
pub fn tree_columns() -> Columns {
    base(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::resources::processes::sort::tests::process;

    #[test]
    fn unknown_rates_and_percentages_read_unknown() {
        assert_eq!(rate(None), UNKNOWN);
        assert_eq!(percent(None), UNKNOWN);
        assert_eq!(percent(Some(f64::NAN)), UNKNOWN);
    }

    #[test]
    fn rates_use_binary_units() {
        assert_eq!(rate(Some(2048.0)), "2.0 KiB/s");
    }

    #[test]
    fn unknown_readings_sort_before_known_ones() {
        let known = ProcessRow::flat(ProcessStats {
            gpu_pct: Some(0.0),
            ..process(1)
        });
        let unknown = ProcessRow::flat(process(2));
        assert_eq!(by_gpu(&unknown, &known), Ordering::Less);
    }

    #[test]
    fn only_the_flat_set_sorts() {
        assert!(flat_columns().iter().all(|c| c.sort.is_some()));
        assert!(tree_columns().iter().all(|c| c.sort.is_none()));
    }
}
