//! Process start times in the two units the app's data sources report.

use serde::{Deserialize, Serialize};

/// FILETIME ticks (100 ns) between 1601-01-01 and the Unix epoch.
const FILETIME_UNIX_OFFSET_TICKS: u64 = 116_444_736_000_000_000;
const FILETIME_TICKS_PER_SECOND: u64 = 10_000_000;

/// sysinfo rounds start times to whole seconds from different clocks than the
/// kernel, so an epoch-second start matches within this many seconds.
const EPOCH_TOLERANCE_SECS: u64 = 1;

/// When a process started, as reported by the source that listed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartTime {
    /// Unix seconds (the resources pillar, sysinfo).
    EpochSeconds(u64),
    /// The OS's own unit: Windows FILETIME ticks, Linux `/proc/<pid>/stat`
    /// field 22 clock ticks since boot (the network pillar).
    NativeTicks(u64),
}

/// A live process's start time read from the OS, with the facts needed to
/// convert it to epoch seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservedStart {
    pub native_ticks: u64,
    pub epoch_seconds: u64,
}

impl ObservedStart {
    pub fn from_filetime(filetime: u64) -> Self {
        Self {
            native_ticks: filetime,
            epoch_seconds: filetime_to_unix_seconds(filetime),
        }
    }

    pub fn from_proc_ticks(
        start_ticks: u64,
        boot_time_secs: u64,
        clock_ticks_per_sec: u64,
    ) -> Self {
        Self {
            native_ticks: start_ticks,
            epoch_seconds: proc_ticks_to_unix_seconds(
                start_ticks,
                boot_time_secs,
                clock_ticks_per_sec,
            ),
        }
    }

    /// Whether `expected` names this process: native ticks exactly, epoch
    /// seconds within one second.
    pub fn matches(&self, expected: StartTime) -> bool {
        match expected {
            StartTime::NativeTicks(ticks) => ticks == self.native_ticks,
            StartTime::EpochSeconds(seconds) => {
                seconds.abs_diff(self.epoch_seconds) <= EPOCH_TOLERANCE_SECS
            }
        }
    }
}

pub fn filetime_to_unix_seconds(filetime: u64) -> u64 {
    filetime.saturating_sub(FILETIME_UNIX_OFFSET_TICKS) / FILETIME_TICKS_PER_SECOND
}

pub fn proc_ticks_to_unix_seconds(
    start_ticks: u64,
    boot_time_secs: u64,
    clock_ticks_per_sec: u64,
) -> u64 {
    boot_time_secs + start_ticks / clock_ticks_per_sec.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_converts_to_unix_seconds() {
        // 2024-01-01T00:00:00Z
        let filetime = 133_485_408_000_000_000;
        assert_eq!(filetime_to_unix_seconds(filetime), 1_704_067_200);
        assert_eq!(
            filetime_to_unix_seconds(filetime + 9_999_999),
            1_704_067_200
        );
        assert_eq!(filetime_to_unix_seconds(0), 0);
    }

    #[test]
    fn proc_ticks_convert_to_unix_seconds() {
        assert_eq!(
            proc_ticks_to_unix_seconds(12_345, 1_700_000_000, 100),
            1_700_000_123
        );
        assert_eq!(proc_ticks_to_unix_seconds(5, 10, 0), 15);
    }

    #[test]
    fn matching_honours_each_unit() {
        let observed = ObservedStart::from_filetime(133_485_408_000_000_000);
        assert!(observed.matches(StartTime::NativeTicks(133_485_408_000_000_000)));
        assert!(!observed.matches(StartTime::NativeTicks(133_485_408_000_000_001)));
        assert!(observed.matches(StartTime::EpochSeconds(1_704_067_201)));
        assert!(observed.matches(StartTime::EpochSeconds(1_704_067_199)));
        assert!(!observed.matches(StartTime::EpochSeconds(1_704_067_202)));
        let linux = ObservedStart::from_proc_ticks(12_345, 1_700_000_000, 100);
        assert!(linux.matches(StartTime::NativeTicks(12_345)));
        assert!(linux.matches(StartTime::EpochSeconds(1_700_000_123)));
        assert!(!linux.matches(StartTime::EpochSeconds(1_700_000_125)));
    }
}
