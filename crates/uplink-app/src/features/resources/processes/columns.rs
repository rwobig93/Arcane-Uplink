//! Row model and column set of the process table.

use std::cmp::Ordering;

use iced::widget::text;
use iced::Element;
use uplink_proto::resources::{ProcessIoScope, ProcessStats};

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

/// Share of the whole machine, the figure the History per-app charts use.
fn cpu_total_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(percent(row.stats.cpu_total_pct))
}

/// Per-core percent, shown only when the agent does not report the machine share.
fn cpu_core_cell(row: &ProcessRow) -> Element<'_, Message> {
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

fn service_cell(row: &ProcessRow) -> Element<'_, Message> {
    cell(row.stats.service.clone().unwrap_or_default())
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

fn by_cpu_total(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    by_optional(a.stats.cpu_total_pct, b.stats.cpu_total_pct)
}

fn by_cpu_core(a: &ProcessRow, b: &ProcessRow) -> Ordering {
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

fn by_service(a: &ProcessRow, b: &ProcessRow) -> Ordering {
    let key = |row: &ProcessRow| row.stats.service.as_deref().unwrap_or("").to_lowercase();
    key(a).cmp(&key(b))
}

type Columns = Vec<Column<ProcessRow, Message>>;
type CellFn = for<'a> fn(&'a ProcessRow) -> Element<'a, Message>;
type CompareFn = fn(&ProcessRow, &ProcessRow) -> Ordering;

/// What the numeric columns mean for the agent that answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnBasis {
    pub io: ProcessIoScope,
    /// Every row carries the share of the whole machine; otherwise CPU shows the per-core figure.
    pub cpu_total: bool,
}

impl Default for ColumnBasis {
    fn default() -> Self {
        Self {
            io: ProcessIoScope::default(),
            cpu_total: true,
        }
    }
}

impl ColumnBasis {
    /// The basis the rows support: the machine share only when no row lacks it.
    pub fn for_rows<'a>(
        io: ProcessIoScope,
        rows: impl IntoIterator<Item = &'a ProcessStats>,
    ) -> Self {
        Self {
            io,
            cpu_total: rows.into_iter().all(|row| row.cpu_total_pct.is_some()),
        }
    }

    fn cpu_title(self) -> &'static str {
        if self.cpu_total {
            "CPU"
        } else {
            "CPU (per core)"
        }
    }

    /// Windows counts file, network and device bytes together, so it is not called "Disk".
    fn io_read_title(self) -> &'static str {
        match self.io {
            ProcessIoScope::AllIo => "I/O read",
            _ => "Disk read",
        }
    }

    fn io_write_title(self) -> &'static str {
        match self.io {
            ProcessIoScope::AllIo => "I/O write",
            _ => "Disk write",
        }
    }

    /// Label of the sort chip for the I/O columns.
    pub fn io_sort_label(self) -> &'static str {
        match self.io {
            ProcessIoScope::AllIo => "I/O",
            _ => "Disk activity",
        }
    }

    /// What the I/O columns cover, for a tooltip; `None` when there is nothing to add.
    pub fn io_help(self) -> Option<&'static str> {
        match self.io {
            ProcessIoScope::AllIo => Some("Includes disk, network and device transfers"),
            ProcessIoScope::OwnProcessesOnly => Some("Not readable for processes of other users"),
            ProcessIoScope::Unavailable => Some("This computer does not report per-process I/O"),
            ProcessIoScope::Disk => None,
        }
    }
}

fn base(basis: ColumnBasis, sortable: bool) -> Columns {
    let (cpu_cell, by_cpu): (CellFn, CompareFn) = if basis.cpu_total {
        (cpu_total_cell, by_cpu_total)
    } else {
        (cpu_core_cell, by_cpu_core)
    };
    let cpu_width = if basis.cpu_total { 80.0 } else { 120.0 };
    let mut columns = vec![
        Column::new("name", "Name", name_cell).fill(3),
        Column::new("pid", "PID", pid_cell).fixed(80.0),
        Column::new("cpu", basis.cpu_title(), cpu_cell).fixed(cpu_width),
        Column::new("memory", "Memory", memory_cell).fixed(110.0),
        Column::new("disk_read", basis.io_read_title(), disk_read_cell).fixed(120.0),
        Column::new("disk_write", basis.io_write_title(), disk_write_cell).fixed(120.0),
        Column::new("gpu", "GPU", gpu_cell).fixed(80.0),
        Column::new("service", "Service", service_cell).fill(2),
    ];
    if sortable {
        let compare: [CompareFn; 8] = [
            by_name,
            by_pid,
            by_cpu,
            by_memory,
            by_disk_read,
            by_disk_write,
            by_gpu,
            by_service,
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
pub fn flat_columns(basis: ColumnBasis) -> Columns {
    base(basis, true)
}

/// Tree view: siblings are ordered before flattening, so headers do not sort.
pub fn tree_columns(basis: ColumnBasis) -> Columns {
    base(basis, false)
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
    fn machine_share_renders_with_one_decimal() {
        assert_eq!(percent(Some(12.5)), "12.5%");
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
        let basis = ColumnBasis::default();
        assert!(flat_columns(basis).iter().all(|c| c.sort.is_some()));
        assert!(tree_columns(basis).iter().all(|c| c.sort.is_none()));
    }

    fn titles(basis: ColumnBasis) -> Vec<&'static str> {
        flat_columns(basis).iter().map(|c| c.title).collect()
    }

    #[test]
    fn io_headers_follow_the_scope() {
        let windows = ColumnBasis {
            io: ProcessIoScope::AllIo,
            cpu_total: true,
        };
        assert!(titles(windows).contains(&"I/O read"));
        assert!(titles(windows).contains(&"I/O write"));
        assert_eq!(windows.io_sort_label(), "I/O");
        assert_eq!(
            windows.io_help(),
            Some("Includes disk, network and device transfers")
        );
        for io in [ProcessIoScope::Disk, ProcessIoScope::OwnProcessesOnly] {
            let basis = ColumnBasis {
                io,
                cpu_total: true,
            };
            assert!(titles(basis).contains(&"Disk read"));
            assert!(titles(basis).contains(&"Disk write"));
            assert_eq!(basis.io_sort_label(), "Disk activity");
        }
        let own = ColumnBasis {
            io: ProcessIoScope::OwnProcessesOnly,
            cpu_total: true,
        };
        assert_eq!(
            own.io_help(),
            Some("Not readable for processes of other users")
        );
    }

    #[test]
    fn rows_without_a_machine_share_get_the_per_core_header() {
        let with = ProcessStats {
            cpu_total_pct: Some(1.0),
            ..process(1)
        };
        let both = [with.clone(), process(2)];
        assert!(ColumnBasis::for_rows(ProcessIoScope::Disk, [&with]).cpu_total);
        let basis = ColumnBasis::for_rows(ProcessIoScope::Disk, &both);
        assert!(!basis.cpu_total);
        assert!(titles(basis).contains(&"CPU (per core)"));
        assert!(titles(ColumnBasis::default()).contains(&"CPU"));
    }

    #[test]
    fn unknown_machine_share_sorts_first() {
        let known = ProcessRow::flat(ProcessStats {
            cpu_total_pct: Some(3.0),
            ..process(1)
        });
        assert_eq!(
            by_cpu_total(&ProcessRow::flat(process(2)), &known),
            Ordering::Less
        );
    }
}
