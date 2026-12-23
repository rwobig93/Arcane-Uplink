//! Splits physical memory into the seven categories the Memory tab shows,
//! from a [`MemoryBreakdown`] and per-category process sums. The same
//! function serves Windows and Linux, and its categories always add up to
//! exactly `MemoryBreakdown::total`.
//!
//! - Free is `free`; Cache/standby is `cache_standby + modified`. A
//!   breakdown never carries a separate file-cache total, so the standby list
//!   cannot be counted twice.
//! - Kernel is the paged and nonpaged pools, `kernel_other`, and the kernel
//!   processes' resident memory from [`ProcessMemory::kernel`]. `compressed`
//!   is not added: on Windows it is the Memory Compression process, which
//!   the caller already counts under kernel processes.
//! - Apps, Services and System are process working sets (Windows) or RSS
//!   (Linux). Those count a shared page once per process that maps it, so
//!   when their sum exceeds what Free, Cache/standby and Kernel leave over,
//!   all three are scaled down proportionally to fit.
//! - Shared/unaccounted is what is left, never negative. When Free,
//!   Cache/standby and Kernel alone exceed `total`, those three are scaled
//!   down to `total` and every other category is 0.
//!
//! Absent (`None`) figures count as 0, so their memory lands in
//! Shared/unaccounted. Proportional scaling hands out rounding remainders by
//! largest remainder, so the sum is exact to the byte.

use super::MemoryBreakdown;

/// One slice of physical memory, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MemoryCategory {
    Apps,
    Services,
    System,
    Kernel,
    CacheStandby,
    SharedUnaccounted,
    Free,
}

impl MemoryCategory {
    pub const ALL: [Self; 7] = [
        Self::Apps,
        Self::Services,
        Self::System,
        Self::Kernel,
        Self::CacheStandby,
        Self::SharedUnaccounted,
        Self::Free,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Apps => "Apps",
            Self::Services => "Services",
            Self::System => "System",
            Self::Kernel => "Kernel",
            Self::CacheStandby => "Cache/standby",
            Self::SharedUnaccounted => "Shared/unaccounted",
            Self::Free => "Free",
        }
    }
}

/// Raw resident memory of processes, summed per category by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessMemory {
    pub apps: u64,
    pub services: u64,
    pub system: u64,
    /// Kernel-side processes, each counted once: Windows `System`,
    /// `Registry` and `Memory Compression`; Linux kernel threads.
    pub kernel: u64,
}

/// Bytes per [`MemoryCategory`]; the seven figures sum to the breakdown's
/// `total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryAllocation {
    pub apps: u64,
    pub services: u64,
    pub system: u64,
    pub kernel: u64,
    pub cache_standby: u64,
    pub shared_unaccounted: u64,
    pub free: u64,
    /// Apps + Services + System before scaling, and after.
    process_raw: u64,
    process_scaled: u64,
}

impl MemoryAllocation {
    pub fn get(&self, category: MemoryCategory) -> u64 {
        match category {
            MemoryCategory::Apps => self.apps,
            MemoryCategory::Services => self.services,
            MemoryCategory::System => self.system,
            MemoryCategory::Kernel => self.kernel,
            MemoryCategory::CacheStandby => self.cache_standby,
            MemoryCategory::SharedUnaccounted => self.shared_unaccounted,
            MemoryCategory::Free => self.free,
        }
    }

    /// Every category with its bytes, in display order.
    pub fn categories(&self) -> [(MemoryCategory, u64); 7] {
        MemoryCategory::ALL.map(|category| (category, self.get(category)))
    }

    /// Sum of all categories; equals the breakdown's `total`.
    pub fn total(&self) -> u64 {
        MemoryCategory::ALL
            .iter()
            .map(|category| self.get(*category))
            .sum()
    }

    /// One app, service or system process group's raw memory scaled by the
    /// factor its category was scaled by, so rows add up to their category
    /// (to within rounding).
    pub fn scale_process(&self, raw: u64) -> u64 {
        if self.process_raw == 0 || self.process_scaled >= self.process_raw {
            return raw;
        }
        (u128::from(raw) * u128::from(self.process_scaled) / u128::from(self.process_raw)) as u64
    }
}

/// The allocation of `breakdown.total` described in the module docs.
pub fn allocate(breakdown: &MemoryBreakdown, processes: ProcessMemory) -> MemoryAllocation {
    let total = breakdown.total;
    let figure = |value: Option<u64>| value.unwrap_or(0);
    let free = figure(breakdown.free);
    let cache = figure(breakdown.cache_standby).saturating_add(figure(breakdown.modified));
    let kernel = figure(breakdown.kernel_paged)
        .saturating_add(figure(breakdown.kernel_nonpaged))
        .saturating_add(figure(breakdown.kernel_other))
        .saturating_add(processes.kernel);
    let raw = [processes.apps, processes.services, processes.system];
    let process_raw = raw
        .iter()
        .fold(0u64, |sum, value| sum.saturating_add(*value));

    let fixed = u128::from(free) + u128::from(cache) + u128::from(kernel);
    if fixed > u128::from(total) {
        let [free, cache_standby, kernel] = scale_to([free, cache, kernel], total);
        return MemoryAllocation {
            kernel,
            cache_standby,
            free,
            process_raw,
            ..MemoryAllocation::default()
        };
    }

    let remainder = total - fixed as u64;
    let [apps, services, system] = if u128::from(process_raw) > u128::from(remainder) {
        scale_to(raw, remainder)
    } else {
        raw
    };
    let process_scaled = apps + services + system;
    MemoryAllocation {
        apps,
        services,
        system,
        kernel,
        cache_standby: cache,
        shared_unaccounted: remainder - process_scaled,
        free,
        process_raw,
        process_scaled,
    }
}

/// Scales `values` proportionally so they sum to exactly `target`, handing
/// the rounding remainder out by largest remainder (ties to the earlier
/// value). `values` must sum to more than `target`.
fn scale_to<const N: usize>(values: [u64; N], target: u64) -> [u64; N] {
    let sum: u128 = values.iter().map(|value| u128::from(*value)).sum();
    if sum == 0 {
        return [0; N];
    }
    let target_wide = u128::from(target);
    let mut out = [0u64; N];
    let mut remainders = [(0u128, 0usize); N];
    let mut assigned = 0u128;
    for (index, value) in values.iter().enumerate() {
        let exact = u128::from(*value) * target_wide;
        out[index] = (exact / sum) as u64;
        remainders[index] = (exact % sum, index);
        assigned += exact / sum;
    }
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let leftover = (target_wide - assigned) as usize;
    for (_, index) in remainders.iter().take(leftover) {
        out[*index] += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1_048_576;

    fn breakdown(total: u64) -> MemoryBreakdown {
        MemoryBreakdown {
            total,
            ..MemoryBreakdown::default()
        }
    }

    fn assert_exact(allocation: &MemoryAllocation, total: u64) {
        assert_eq!(allocation.total(), total, "{allocation:?}");
        let summed: u128 = allocation
            .categories()
            .iter()
            .map(|(_, bytes)| u128::from(*bytes))
            .sum();
        assert_eq!(summed, u128::from(total));
    }

    #[test]
    fn categories_fit_total_without_scaling_when_processes_fit() {
        let input = MemoryBreakdown {
            free: Some(1_000 * MIB),
            cache_standby: Some(3_000 * MIB),
            modified: Some(100 * MIB),
            kernel_paged: Some(400 * MIB),
            kernel_nonpaged: Some(200 * MIB),
            ..breakdown(16_384 * MIB)
        };
        let processes = ProcessMemory {
            apps: 5_000 * MIB,
            services: 2_000 * MIB,
            system: 500 * MIB,
            kernel: 300 * MIB,
        };
        let allocation = allocate(&input, processes);
        assert_eq!(allocation.free, 1_000 * MIB);
        assert_eq!(allocation.cache_standby, 3_100 * MIB);
        assert_eq!(allocation.kernel, 900 * MIB);
        assert_eq!(allocation.apps, 5_000 * MIB);
        assert_eq!(allocation.services, 2_000 * MIB);
        assert_eq!(allocation.system, 500 * MIB);
        assert_eq!(allocation.shared_unaccounted, 3_884 * MIB);
        assert_eq!(allocation.scale_process(123), 123);
        assert_exact(&allocation, 16_384 * MIB);
    }

    #[test]
    fn over_counted_working_sets_are_scaled_into_the_remainder() {
        // Free 2000 + cache 4000 + kernel 1000 leaves 1000 for processes,
        // whose working sets claim 4000.
        let input = MemoryBreakdown {
            free: Some(2_000),
            cache_standby: Some(4_000),
            kernel_paged: Some(600),
            kernel_nonpaged: Some(300),
            // The compressed store is the Memory Compression process below.
            compressed: Some(100),
            ..breakdown(8_000)
        };
        let processes = ProcessMemory {
            apps: 2_001,
            services: 1_333,
            system: 666,
            kernel: 100,
        };
        let allocation = allocate(&input, processes);
        assert_eq!(allocation.kernel, 1_000, "Memory Compression counted once");
        assert_eq!(allocation.free, 2_000);
        assert_eq!(allocation.cache_standby, 4_000);
        assert_eq!(
            allocation.apps + allocation.services + allocation.system,
            1_000
        );
        // 2001/4000, 1333/4000 and 666/4000 of 1000 are 500.25, 333.25 and
        // 166.5: floors 500, 333, 166 and the one leftover byte goes to the
        // largest remainder (System).
        assert_eq!(
            [allocation.apps, allocation.services, allocation.system],
            [500, 333, 167]
        );
        assert_eq!(allocation.shared_unaccounted, 0);
        assert_eq!(allocation.scale_process(4_000), 1_000);
        assert_exact(&allocation, 8_000);
    }

    #[test]
    fn fixed_categories_over_total_are_scaled_to_total() {
        // A stale standby list plus pools that overlap it exceed total.
        let input = MemoryBreakdown {
            free: Some(3_000),
            cache_standby: Some(5_000),
            modified: Some(1_000),
            kernel_paged: Some(1_500),
            kernel_nonpaged: Some(500),
            ..breakdown(10_000)
        };
        let processes = ProcessMemory {
            apps: 4_000,
            services: 1_000,
            system: 1_000,
            kernel: 1_000,
        };
        let allocation = allocate(&input, processes);
        // Free 3000, cache 6000 and kernel 3000 scaled from 12000 to 10000.
        assert_eq!(allocation.free, 2_500);
        assert_eq!(allocation.cache_standby, 5_000);
        assert_eq!(allocation.kernel, 2_500);
        assert_eq!(allocation.apps, 0);
        assert_eq!(allocation.services, 0);
        assert_eq!(allocation.system, 0);
        assert_eq!(allocation.shared_unaccounted, 0);
        assert_eq!(allocation.scale_process(4_000), 0);
        assert_exact(&allocation, 10_000);
    }

    #[test]
    fn missing_figures_count_as_zero_and_land_in_shared() {
        // Windows without the memory list privilege: no free, standby or
        // modified figures.
        let input = MemoryBreakdown {
            kernel_paged: Some(700),
            kernel_nonpaged: Some(300),
            ..breakdown(10_000)
        };
        let processes = ProcessMemory {
            apps: 3_000,
            services: 1_000,
            system: 500,
            kernel: 200,
        };
        let allocation = allocate(&input, processes);
        assert_eq!(allocation.free, 0);
        assert_eq!(allocation.cache_standby, 0);
        assert_eq!(allocation.kernel, 1_200);
        assert_eq!(allocation.shared_unaccounted, 4_300);
        assert_exact(&allocation, 10_000);
    }

    #[test]
    fn linux_figures_use_the_same_shape() {
        // MemFree, page cache without Shmem, slab + stacks + page tables +
        // vmalloc; Shmem stays in the leftover.
        let input = MemoryBreakdown {
            free: Some(4_000),
            cache_standby: Some(6_000),
            kernel_other: Some(1_000),
            shared: Some(500),
            ..breakdown(16_000)
        };
        let processes = ProcessMemory {
            apps: 3_000,
            services: 1_000,
            system: 0,
            kernel: 0,
        };
        let allocation = allocate(&input, processes);
        assert_eq!(allocation.kernel, 1_000);
        assert_eq!(allocation.shared_unaccounted, 1_000);
        assert_exact(&allocation, 16_000);
    }

    #[test]
    fn totals_only_breakdown_and_empty_input_are_exact() {
        let input = MemoryBreakdown {
            free: Some(6_000),
            ..breakdown(8_000)
        };
        let allocation = allocate(&input, ProcessMemory::default());
        assert_eq!(allocation.free, 6_000);
        assert_eq!(allocation.shared_unaccounted, 2_000);
        assert_exact(&allocation, 8_000);

        let empty = allocate(&MemoryBreakdown::default(), ProcessMemory::default());
        assert_exact(&empty, 0);
    }

    #[test]
    fn sums_are_exact_for_awkward_ratios() {
        for total in [1u64, 7, 1_000_003, 34_359_738_368] {
            let input = MemoryBreakdown {
                free: Some(total / 7),
                cache_standby: Some(total / 5),
                kernel_paged: Some(total / 11),
                ..breakdown(total)
            };
            let processes = ProcessMemory {
                apps: total,
                services: total / 3,
                system: total / 13 + 1,
                kernel: total / 17,
            };
            let allocation = allocate(&input, processes);
            assert_exact(&allocation, total);
            assert!(allocation.apps >= allocation.services);
        }
    }

    #[test]
    fn huge_inputs_do_not_overflow() {
        let input = MemoryBreakdown {
            free: Some(u64::MAX),
            cache_standby: Some(u64::MAX),
            modified: Some(u64::MAX),
            kernel_paged: Some(u64::MAX),
            ..breakdown(u64::MAX)
        };
        let processes = ProcessMemory {
            apps: u64::MAX,
            services: u64::MAX,
            system: u64::MAX,
            kernel: u64::MAX,
        };
        assert_exact(&allocate(&input, processes), u64::MAX);
    }

    #[test]
    fn labels_follow_display_order() {
        let labels: Vec<_> = MemoryCategory::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(
            labels,
            [
                "Apps",
                "Services",
                "System",
                "Kernel",
                "Cache/standby",
                "Shared/unaccounted",
                "Free"
            ]
        );
    }
}
