//! Client-side ordering and filtering of the process list.

use uplink_proto::resources::{ProcessSort, ProcessStats};

use crate::kit::search_field::matches;

fn key(process: &ProcessStats, sort: ProcessSort) -> f64 {
    match sort {
        ProcessSort::Cpu => process.cpu_pct,
        ProcessSort::Memory => process.memory_bytes as f64,
        ProcessSort::DiskIo => {
            process.disk_read_bps.unwrap_or(0.0) + process.disk_write_bps.unwrap_or(0.0)
        }
        ProcessSort::Gpu => process.gpu_pct.unwrap_or(0.0),
    }
}

/// Descending by one of the numeric columns; unknown disk and GPU readings count as zero.
pub fn sort_processes(processes: &[ProcessStats], sort: ProcessSort) -> Vec<ProcessStats> {
    let mut sorted = processes.to_vec();
    sorted.sort_by(|a, b| key(b, sort).total_cmp(&key(a, sort)));
    sorted
}

/// Matches the query terms (see `kit::search_field::matches`) against the process name and
/// executable path together; a blank query matches everything.
pub fn filter_processes(processes: &[ProcessStats], query: &str) -> Vec<ProcessStats> {
    processes
        .iter()
        .filter(|p| {
            matches(
                query,
                &format!("{} {}", p.name, p.exe_path.as_deref().unwrap_or("")),
            )
        })
        .cloned()
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn process(pid: u32) -> ProcessStats {
        ProcessStats {
            pid,
            start_time_ticks: 0,
            name: "proc".into(),
            exe_path: None,
            app_identity_id: None,
            cpu_pct: 0.0,
            memory_bytes: 0,
            disk_read_bps: None,
            disk_write_bps: None,
            gpu_pct: None,
            ppid: None,
            cpu_total_pct: None,
            service: None,
        }
    }

    fn pids(processes: &[ProcessStats]) -> Vec<u32> {
        processes.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn sorts_descending_by_cpu() {
        let input = [(1, 5.0), (2, 90.0), (3, 40.0)].map(|(pid, cpu)| ProcessStats {
            cpu_pct: cpu,
            ..process(pid)
        });
        assert_eq!(pids(&sort_processes(&input, ProcessSort::Cpu)), [2, 3, 1]);
    }

    #[test]
    fn sorts_descending_by_memory() {
        let input = [(1, 100), (2, 900)].map(|(pid, memory)| ProcessStats {
            memory_bytes: memory,
            ..process(pid)
        });
        assert_eq!(pids(&sort_processes(&input, ProcessSort::Memory)), [2, 1]);
    }

    #[test]
    fn sorts_by_combined_disk_io_with_unknown_as_zero() {
        let input = [
            ProcessStats {
                disk_read_bps: Some(10.0),
                disk_write_bps: Some(10.0),
                ..process(1)
            },
            process(2),
            ProcessStats {
                disk_read_bps: Some(100.0),
                ..process(3)
            },
        ];
        assert_eq!(
            pids(&sort_processes(&input, ProcessSort::DiskIo)),
            [3, 1, 2]
        );
    }

    #[test]
    fn sorts_by_gpu_with_unknown_as_zero() {
        let input = [
            process(1),
            ProcessStats {
                gpu_pct: Some(50.0),
                ..process(2)
            },
        ];
        assert_eq!(pids(&sort_processes(&input, ProcessSort::Gpu)), [2, 1]);
    }

    #[test]
    fn sorting_leaves_the_input_alone() {
        let input = [
            ProcessStats {
                cpu_pct: 1.0,
                ..process(1)
            },
            ProcessStats {
                cpu_pct: 2.0,
                ..process(2)
            },
        ];
        sort_processes(&input, ProcessSort::Cpu);
        assert_eq!(pids(&input), [1, 2]);
    }

    fn named() -> [ProcessStats; 2] {
        [
            ProcessStats {
                name: "chrome.exe".into(),
                exe_path: Some("C:\\Program Files\\Chrome\\chrome.exe".into()),
                ..process(1)
            },
            ProcessStats {
                name: "svchost.exe".into(),
                ..process(2)
            },
        ]
    }

    #[test]
    fn filter_matches_name_case_insensitively() {
        assert_eq!(pids(&filter_processes(&named(), "CHROME")), [1]);
    }

    #[test]
    fn filter_matches_executable_path() {
        assert_eq!(pids(&filter_processes(&named(), "Program Files")), [1]);
    }

    #[test]
    fn filter_combines_terms_across_name_and_path() {
        assert_eq!(pids(&filter_processes(&named(), "program chrome")), [1]);
        assert!(filter_processes(&named(), "program svchost").is_empty());
    }

    #[test]
    fn blank_query_returns_everything() {
        assert_eq!(filter_processes(&named(), "   ").len(), 2);
    }

    #[test]
    fn filter_returns_nothing_when_nothing_matches() {
        assert!(filter_processes(&named(), "no-such-process").is_empty());
    }

    #[test]
    fn filter_skips_unknown_paths() {
        assert_eq!(pids(&filter_processes(&named(), "svchost")), [2]);
    }
}
