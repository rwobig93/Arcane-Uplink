//! Helpers shared by the store benchmarks: process CPU time and on-disk size.

#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

/// User and kernel CPU time consumed by this process so far.
#[derive(Debug, Clone, Copy, Default)]
pub struct CpuTimes {
    pub user: Duration,
    pub kernel: Duration,
}

impl CpuTimes {
    /// Reads the cumulative CPU time of the current process.
    pub fn now() -> Self {
        platform::process_cpu_times()
    }

    /// CPU time spent since `earlier`.
    pub fn since(self, earlier: CpuTimes) -> CpuTimes {
        CpuTimes {
            user: self.user.saturating_sub(earlier.user),
            kernel: self.kernel.saturating_sub(earlier.kernel),
        }
    }

    pub fn total(self) -> Duration {
        self.user + self.kernel
    }
}

impl std::fmt::Display for CpuTimes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:.2}s cpu ({:.2}s user + {:.2}s kernel)",
            self.total().as_secs_f64(),
            self.user.as_secs_f64(),
            self.kernel.as_secs_f64()
        )
    }
}

#[cfg(windows)]
mod platform {
    use super::CpuTimes;
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        /// FILETIME counts 100 ns ticks.
        fn duration(self) -> Duration {
            let ticks = (u64::from(self.high) << 32) | u64::from(self.low);
            Duration::from_nanos(ticks.saturating_mul(100))
        }
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(
            process: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    pub fn process_cpu_times() -> CpuTimes {
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: the pseudo-handle from GetCurrentProcess is always valid and
        // every out pointer refers to a live, writable FILETIME.
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok == 0 {
            return CpuTimes::default();
        }
        CpuTimes {
            user: user.duration(),
            kernel: kernel.duration(),
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operations: u64,
        write_operations: u64,
        other_operations: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcessIoCounters(process: isize, counters: *mut IoCounters) -> i32;
    }

    pub fn process_write_bytes() -> u64 {
        let mut counters = IoCounters::default();
        // SAFETY: the pseudo-handle is always valid and `counters` is a live,
        // writable IO_COUNTERS-shaped struct.
        let ok = unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut counters) };
        if ok == 0 {
            0
        } else {
            counters.write_bytes
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::CpuTimes;
    use std::time::Duration;

    /// `utime` and `stime` in `/proc/self/stat` count clock ticks; Linux
    /// reports them at the user-visible rate of 100 per second.
    const TICKS_PER_SECOND: f64 = 100.0;

    pub fn process_cpu_times() -> CpuTimes {
        let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
            return CpuTimes::default();
        };
        // The command name (field 2) may contain spaces; fields restart after
        // the closing parenthesis, where utime and stime are fields 14 and 15.
        let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
            return CpuTimes::default();
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let ticks = |index: usize| {
            fields
                .get(index)
                .and_then(|f| f.parse::<f64>().ok())
                .map(|t| Duration::from_secs_f64(t / TICKS_PER_SECOND))
                .unwrap_or_default()
        };
        CpuTimes {
            user: ticks(11),
            kernel: ticks(12),
        }
    }

    pub fn process_write_bytes() -> u64 {
        std::fs::read_to_string("/proc/self/io")
            .ok()
            .and_then(|io| {
                io.lines()
                    .find_map(|line| line.strip_prefix("write_bytes:"))
                    .and_then(|v| v.trim().parse().ok())
            })
            .unwrap_or(0)
    }
}

/// Bytes the process has written to storage so far (WAL, main file and
/// everything else it writes).
pub fn process_write_bytes() -> u64 {
    platform::process_write_bytes()
}

/// Main database file plus its `-wal` sidecar, in bytes.
pub fn db_and_wal_bytes(db_path: &Path) -> (u64, u64) {
    let main = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let mut wal_path = db_path.as_os_str().to_owned();
    wal_path.push("-wal");
    let wal = std::fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0);
    (main, wal)
}

pub fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}
