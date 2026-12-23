//! Turns the process list and the memory breakdown into table rows. The category totals come
//! from [`uplink_proto::resources::allocate`]; this module only classifies and groups processes.

use std::collections::HashMap;

use uplink_proto::resources::{
    allocate, MemoryAllocation, MemoryBreakdown, MemoryCategory, ProcessMemory, ProcessStats,
    MAX_PROCESS_LIMIT,
};

/// Windows processes whose memory is the kernel's own; each is counted once, as Kernel.
const WINDOWS_KERNEL_PROCESSES: [&str; 3] = ["system", "registry", "memory compression"];

/// Executable locations of the operating system itself, lower-case with `/` separators.
const SYSTEM_DIRECTORIES: [&str; 6] = [
    "/windows/",
    "/usr/lib/systemd/",
    "/lib/systemd/",
    "/usr/lib/udev/",
    "/usr/sbin/",
    "/sbin/",
];

/// One table row: an app, a service, or one of the breakdown's own slices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    pub name: String,
    pub category: MemoryCategory,
    pub bytes: u64,
    /// Total physical memory, the base of the percentage column.
    pub total: u64,
    /// Processes behind the row; `None` for slices that are not made of processes.
    pub processes: Option<u32>,
}

impl MemoryRow {
    /// Fraction of total memory, 0 to 1.
    pub fn share(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.bytes as f64 / self.total as f64
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub rows: Vec<MemoryRow>,
    pub allocation: MemoryAllocation,
    /// The process list hit its limit, so memory of the processes beyond it is not in any group.
    pub truncated: bool,
}

/// Which process category a process belongs to: Kernel, Services, System or Apps.
pub fn classify(process: &ProcessStats) -> MemoryCategory {
    if is_kernel(process) {
        MemoryCategory::Kernel
    } else if process.service.is_some() {
        MemoryCategory::Services
    } else if is_system_path(process.exe_path.as_deref()) {
        MemoryCategory::System
    } else {
        MemoryCategory::Apps
    }
}

fn is_kernel(process: &ProcessStats) -> bool {
    if process.pid == 2 || process.ppid == Some(2) {
        return true;
    }
    let no_executable = process.exe_path.as_deref().is_none_or(str::is_empty);
    no_executable
        && WINDOWS_KERNEL_PROCESSES
            .iter()
            .any(|name| process.name.eq_ignore_ascii_case(name))
}

/// Whether the path lies in the Windows directory or a system daemon directory. A drive letter
/// and the path separator style do not matter.
fn is_system_path(path: Option<&str>) -> bool {
    let Some(path) = path else {
        return false;
    };
    let normalised = path.replace('\\', "/").to_lowercase();
    let without_drive = match normalised.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => &normalised[2..],
        _ => normalised.as_str(),
    };
    SYSTEM_DIRECTORIES
        .iter()
        .any(|directory| without_drive.starts_with(directory))
}

#[derive(Default)]
struct Group {
    name: String,
    largest: u64,
    bytes: u64,
    count: u32,
}

/// Rows for every app, service and breakdown slice; the seven categories add up to
/// `breakdown.total`.
pub fn build(processes: &[ProcessStats], breakdown: &MemoryBreakdown) -> Model {
    let mut sums = ProcessMemory::default();
    let mut kernel_processes = 0u32;
    let mut groups: HashMap<(MemoryCategory, String), Group> = HashMap::new();
    for process in processes {
        let category = classify(process);
        let bytes = process.memory_bytes;
        match category {
            MemoryCategory::Kernel => {
                sums.kernel = sums.kernel.saturating_add(bytes);
                kernel_processes += 1;
                continue;
            }
            MemoryCategory::Services => sums.services = sums.services.saturating_add(bytes),
            MemoryCategory::System => sums.system = sums.system.saturating_add(bytes),
            _ => sums.apps = sums.apps.saturating_add(bytes),
        }
        let (key, name) = match (category, &process.service) {
            (MemoryCategory::Services, Some(service)) => (service.to_lowercase(), service.clone()),
            _ => (
                process
                    .app_identity_id
                    .clone()
                    .unwrap_or_else(|| process.name.to_lowercase()),
                process.name.clone(),
            ),
        };
        let group = groups.entry((category, key)).or_default();
        group.bytes = group.bytes.saturating_add(bytes);
        group.count += 1;
        if group.name.is_empty() || bytes > group.largest {
            group.largest = bytes;
            group.name = name;
        }
    }

    let allocation = allocate(breakdown, sums);
    let total = breakdown.total;
    let mut rows: Vec<MemoryRow> = groups
        .into_iter()
        .map(|((category, _), group)| MemoryRow {
            name: group.name,
            category,
            bytes: allocation.scale_process(group.bytes),
            total,
            processes: Some(group.count),
        })
        .collect();
    // The map's order is arbitrary; a fixed order keeps equal-sized rows from jumping around.
    rows.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    for category in [
        MemoryCategory::Kernel,
        MemoryCategory::CacheStandby,
        MemoryCategory::SharedUnaccounted,
        MemoryCategory::Free,
    ] {
        rows.push(MemoryRow {
            name: category.label().to_owned(),
            category,
            bytes: allocation.get(category),
            total,
            processes: (category == MemoryCategory::Kernel).then_some(kernel_processes),
        });
    }
    Model {
        rows,
        allocation,
        truncated: processes.len() >= MAX_PROCESS_LIMIT as usize,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn process(pid: u32, name: &str, memory_bytes: u64) -> ProcessStats {
        ProcessStats {
            pid,
            start_time_ticks: 0,
            name: name.into(),
            exe_path: None,
            app_identity_id: None,
            cpu_pct: 0.0,
            memory_bytes,
            disk_read_bps: None,
            disk_write_bps: None,
            gpu_pct: None,
            ppid: None,
            cpu_total_pct: None,
            service: None,
        }
    }

    fn at(mut process: ProcessStats, path: &str) -> ProcessStats {
        process.exe_path = Some(path.into());
        process
    }

    #[test]
    fn windows_kernel_processes_are_kernel() {
        for name in ["System", "Registry", "Memory Compression"] {
            assert_eq!(
                classify(&process(4, name, 1)),
                MemoryCategory::Kernel,
                "{name}"
            );
        }
    }

    #[test]
    fn a_user_program_named_like_a_kernel_process_is_an_app() {
        let imposter = at(process(900, "System", 1), "C:\\Users\\me\\System");
        assert_eq!(classify(&imposter), MemoryCategory::Apps);
    }

    #[test]
    fn linux_kernel_threads_are_kernel() {
        assert_eq!(classify(&process(2, "kthreadd", 0)), MemoryCategory::Kernel);
        let worker = ProcessStats {
            ppid: Some(2),
            ..process(55, "kworker/0:1", 0)
        };
        assert_eq!(classify(&worker), MemoryCategory::Kernel);
    }

    #[test]
    fn a_process_with_a_service_is_a_service() {
        let svc = ProcessStats {
            service: Some("Spooler".into()),
            ..at(
                process(10, "spoolsv.exe", 1),
                "C:\\Windows\\System32\\spoolsv.exe",
            )
        };
        assert_eq!(classify(&svc), MemoryCategory::Services);
    }

    #[test]
    fn operating_system_paths_are_system() {
        for path in [
            "C:\\Windows\\explorer.exe",
            "d:\\WINDOWS\\System32\\dwm.exe",
            "/usr/lib/systemd/systemd-journald",
            "/usr/sbin/cron",
        ] {
            assert_eq!(
                classify(&at(process(10, "x", 1), path)),
                MemoryCategory::System,
                "{path}"
            );
        }
    }

    #[test]
    fn other_programs_are_apps() {
        for path in [
            "C:\\Program Files\\App\\app.exe",
            "C:\\Users\\me\\Windows\\app.exe",
            "/usr/bin/firefox",
        ] {
            assert_eq!(
                classify(&at(process(10, "x", 1), path)),
                MemoryCategory::Apps,
                "{path}"
            );
        }
        assert_eq!(classify(&process(10, "x", 1)), MemoryCategory::Apps);
    }

    fn breakdown(total: u64) -> MemoryBreakdown {
        MemoryBreakdown {
            total,
            free: Some(1000),
            cache_standby: Some(2000),
            kernel_paged: Some(300),
            kernel_nonpaged: Some(200),
            ..MemoryBreakdown::default()
        }
    }

    fn row<'a>(model: &'a Model, name: &str) -> &'a MemoryRow {
        model
            .rows
            .iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("no row {name}"))
    }

    #[test]
    fn processes_of_one_app_are_summed_into_one_row() {
        let app = |pid, bytes| ProcessStats {
            app_identity_id: Some("browser".into()),
            ..process(pid, "browser.exe", bytes)
        };
        let model = build(&[app(11, 100), app(12, 250)], &breakdown(100_000));
        let browser = row(&model, "browser.exe");
        assert_eq!(browser.bytes, 350);
        assert_eq!(browser.processes, Some(2));
        assert_eq!(
            model
                .rows
                .iter()
                .filter(|r| r.category == MemoryCategory::Apps)
                .count(),
            1
        );
    }

    #[test]
    fn processes_of_one_service_are_summed_under_the_service_name() {
        let host = |pid, bytes| ProcessStats {
            service: Some("Dnscache".into()),
            ..process(pid, "svchost.exe", bytes)
        };
        let model = build(&[host(11, 10), host(12, 30)], &breakdown(100_000));
        let service = row(&model, "Dnscache");
        assert_eq!(service.category, MemoryCategory::Services);
        assert_eq!(service.bytes, 40);
    }

    #[test]
    fn categories_sum_to_total_when_working_sets_over_count() {
        let apps = vec![process(11, "a.exe", 6000), process(12, "b.exe", 6000)];
        let model = build(&apps, &breakdown(10_000));
        assert_eq!(model.allocation.total(), 10_000);
        assert_eq!(model.allocation.shared_unaccounted, 0);
        assert_eq!(model.allocation.apps, 10_000 - 1000 - 2000 - 500);
        let process_rows: u64 = model
            .rows
            .iter()
            .filter(|r| r.category == MemoryCategory::Apps)
            .map(|r| r.bytes)
            .sum();
        assert!(model.allocation.apps - process_rows <= 2, "{process_rows}");
        assert_eq!(row(&model, "a.exe").bytes, row(&model, "b.exe").bytes);
    }

    #[test]
    fn leftover_memory_is_shared_unaccounted() {
        let model = build(&[process(1, "a.exe", 1000)], &breakdown(10_000));
        assert_eq!(
            model.allocation.shared_unaccounted,
            10_000 - 1000 - 2000 - 500 - 1000
        );
        assert_eq!(row(&model, "a.exe").bytes, 1000);
    }

    #[test]
    fn memory_compression_is_counted_once_in_kernel() {
        let processes = vec![
            process(4, "System", 100),
            process(5, "Registry", 50),
            process(6, "Memory Compression", 400),
            process(7, "a.exe", 10),
        ];
        let breakdown = MemoryBreakdown {
            compressed: Some(400),
            ..breakdown(100_000)
        };
        let model = build(&processes, &breakdown);
        assert_eq!(model.allocation.kernel, 300 + 200 + 550);
        let kernel = row(&model, "Kernel");
        assert_eq!(kernel.bytes, 1050);
        assert_eq!(kernel.processes, Some(3));
        assert!(model.rows.iter().all(|r| r.name != "Memory Compression"));
        assert_eq!(model.allocation.total(), 100_000);
    }

    #[test]
    fn a_full_process_list_is_marked_truncated() {
        let many: Vec<_> = (0..MAX_PROCESS_LIMIT)
            .map(|i| process(i + 10, "p", 1))
            .collect();
        assert!(build(&many, &breakdown(1_000_000)).truncated);
        assert!(!build(&many[..5], &breakdown(1_000_000)).truncated);
    }
}
