//! System memory breakdown from `/proc/meminfo`.

use std::fs;

use uplink_core::time::now_unix_ms;
use uplink_proto::resources::MemoryBreakdown;

use crate::resources::service::MemoryBreakdownSource;

const MEMINFO: &str = "/proc/meminfo";
const KIB: u64 = 1024;

/// Reads [`MemoryBreakdown`]s from `/proc/meminfo`.
#[derive(Default)]
pub struct LinuxMemoryBreakdown;

impl LinuxMemoryBreakdown {
    pub fn new() -> Self {
        Self
    }
}

impl MemoryBreakdownSource for LinuxMemoryBreakdown {
    fn read(&mut self) -> MemoryBreakdown {
        let text = fs::read_to_string(MEMINFO).unwrap_or_default();
        parse_meminfo(&text, now_unix_ms())
    }
}

/// Value of `key` in bytes. Counts (`HugePages_Total`) carry no unit and are
/// returned unscaled.
fn value(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (name, rest) = line.split_once(':')?;
        if name != key {
            return None;
        }
        let mut parts = rest.split_whitespace();
        let number = parts.next()?.parse::<u64>().ok()?;
        match parts.next() {
            Some("kB") => number.checked_mul(KIB),
            _ => Some(number),
        }
    })
}

/// Sum of the keys that are present, `None` when none are.
fn sum_present(parts: &[Option<u64>]) -> Option<u64> {
    parts
        .iter()
        .flatten()
        .copied()
        .reduce(|a, b| a.saturating_add(b))
}

/// Maps `/proc/meminfo` text to a breakdown. Keys the kernel does not expose
/// leave their field `None`; `total` is 0 when `MemTotal` is absent.
pub fn parse_meminfo(text: &str, sampled_unix_ms: i64) -> MemoryBreakdown {
    let slab = value(text, "Slab")
        .or_else(|| sum_present(&[value(text, "SReclaimable"), value(text, "SUnreclaim")]));
    let modified = sum_present(&[value(text, "Dirty"), value(text, "Writeback")]);
    // Dirty and writeback pages are part of `Cached` and `Buffers`, while
    // `cache_standby` means clean pages only.
    let cache_standby = value(text, "Cached").map(|cached| {
        value(text, "Buffers")
            .unwrap_or(0)
            .saturating_add(cached)
            .saturating_sub(value(text, "Shmem").unwrap_or(0))
            .saturating_sub(modified.unwrap_or(0))
    });
    // Vmapped kernel stacks are already inside `VmallocUsed`, so adding both counts
    // them twice. The larger one also covers kernels that report `VmallocUsed` as 0.
    let stacks_and_vmalloc = value(text, "KernelStack").max(value(text, "VmallocUsed"));
    let hugepages = value(text, "HugePages_Total")
        .zip(value(text, "Hugepagesize"))
        .map(|(count, size)| count.saturating_mul(size));

    MemoryBreakdown {
        total: value(text, "MemTotal").unwrap_or(0),
        free: value(text, "MemFree"),
        cache_standby,
        modified,
        compressed: value(text, "Zswap"),
        kernel_other: sum_present(&[slab, stacks_and_vmalloc, value(text, "PageTables")]),
        shared: value(text, "Shmem"),
        hugepages,
        sampled_unix_ms,
        ..MemoryBreakdown::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZSWAP_HUGEPAGES: &str =
        include_str!("../../../tests/fixtures/resources/proc_meminfo_zswap_hugepages");
    const CONTAINER: &str =
        include_str!("../../../tests/fixtures/resources/proc_meminfo_container");

    #[test]
    fn full_host_maps_every_field() {
        let b = parse_meminfo(ZSWAP_HUGEPAGES, 7);
        assert_eq!(b.total, 32_768_000 * KIB);
        assert_eq!(b.free, Some(1_024_000 * KIB));
        assert_eq!(
            b.cache_standby,
            Some((204_800 + 8_192_000 - 512_000 - 1_024 - 256) * KIB)
        );
        assert_eq!(b.shared, Some(512_000 * KIB));
        assert_eq!(b.modified, Some((1_024 + 256) * KIB));
        assert_eq!(b.compressed, Some(65_536 * KIB));
        assert_eq!(b.kernel_other, Some((600_000 + 51_200 + 102_400) * KIB));
        assert_eq!(b.hugepages, Some(512 * 2_048 * KIB));
        assert_eq!(b.apps_private, None);
        assert_eq!(b.kernel_paged, None);
        assert_eq!(b.kernel_nonpaged, None);
        assert_eq!(b.sampled_unix_ms, 7);
    }

    #[test]
    fn minimal_container_leaves_missing_keys_none() {
        let b = parse_meminfo(CONTAINER, 0);
        assert_eq!(b.total, 2_097_152 * KIB);
        assert_eq!(b.free, Some(786_432 * KIB));
        assert_eq!(b.cache_standby, Some((10_240 + 614_400 - 512) * KIB));
        assert_eq!(b.modified, Some(512 * KIB));
        assert_eq!(b.shared, None);
        assert_eq!(b.compressed, None);
        assert_eq!(b.kernel_other, None);
        assert_eq!(b.hugepages, None);
    }

    #[test]
    fn slab_falls_back_to_reclaimable_plus_unreclaimable() {
        let b = parse_meminfo("MemTotal: 10 kB\nSReclaimable: 4 kB\nSUnreclaim: 2 kB\n", 0);
        assert_eq!(b.kernel_other, Some(6 * KIB));
    }

    #[test]
    fn clean_cache_and_modified_add_up_to_the_file_cache() {
        let text = "Buffers: 10 kB\nCached: 100 kB\nShmem: 20 kB\nDirty: 7 kB\nWriteback: 3 kB\n";
        let b = parse_meminfo(text, 0);
        assert_eq!(
            b.cache_standby.zip(b.modified).map(|(c, m)| c + m),
            Some((10 + 100 - 20) * KIB)
        );
        let oversized = parse_meminfo("Cached: 4 kB\nDirty: 6 kB\nWriteback: 2 kB\n", 0);
        assert_eq!(oversized.cache_standby, Some(0));
    }

    #[test]
    fn kernel_stacks_are_counted_once() {
        let other = |text| parse_meminfo(text, 0).kernel_other;
        assert_eq!(
            other("KernelStack: 8 kB\nVmallocUsed: 0 kB\n"),
            Some(8 * KIB)
        );
        assert_eq!(other("KernelStack: 8 kB\n"), Some(8 * KIB));
        assert_eq!(other("VmallocUsed: 12 kB\n"), Some(12 * KIB));
    }

    #[test]
    fn zero_hugepages_is_zero_but_missing_size_is_none() {
        let zero = parse_meminfo("HugePages_Total: 0\nHugepagesize: 2048 kB\n", 0);
        assert_eq!(zero.hugepages, Some(0));
        let no_size = parse_meminfo("HugePages_Total: 4\n", 0);
        assert_eq!(no_size.hugepages, None);
    }

    #[test]
    fn cache_never_underflows_and_empty_text_is_all_none() {
        let b = parse_meminfo("Cached: 1 kB\nShmem: 5 kB\n", 0);
        assert_eq!(b.cache_standby, Some(0));
        let empty = parse_meminfo("", 0);
        assert_eq!(empty.total, 0);
        assert_eq!(empty.free, None);
        assert_eq!(empty.cache_standby, None);
    }
}
