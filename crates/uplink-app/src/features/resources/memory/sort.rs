//! Column orderings of the memory table.

use std::cmp::Ordering;

use super::model::MemoryRow;

pub fn by_name(a: &MemoryRow, b: &MemoryRow) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}

pub fn by_category(a: &MemoryRow, b: &MemoryRow) -> Ordering {
    a.category.cmp(&b.category)
}

/// Also orders the percentage column, which is a fixed multiple of the bytes.
pub fn by_memory(a: &MemoryRow, b: &MemoryRow) -> Ordering {
    a.bytes.cmp(&b.bytes)
}

pub fn by_processes(a: &MemoryRow, b: &MemoryRow) -> Ordering {
    a.processes.cmp(&b.processes)
}

#[cfg(test)]
mod tests {
    use uplink_proto::resources::MemoryCategory;

    use super::*;

    fn row(name: &str, category: MemoryCategory, bytes: u64) -> MemoryRow {
        MemoryRow {
            name: name.into(),
            category,
            bytes,
            total: 100,
            processes: None,
        }
    }

    #[test]
    fn memory_orders_by_bytes_and_name_ignores_case() {
        let small = row("b", MemoryCategory::Apps, 1);
        let large = row("A", MemoryCategory::Apps, 2);
        assert_eq!(by_memory(&small, &large), Ordering::Less);
        assert_eq!(by_name(&large, &small), Ordering::Less);
    }

    #[test]
    fn category_follows_display_order() {
        let app = row("a", MemoryCategory::Apps, 1);
        let free = row("f", MemoryCategory::Free, 1);
        assert_eq!(by_category(&app, &free), Ordering::Less);
    }
}
