//! Reads when a live process started, so an action can tell it from a later process that
//! reused its pid.

use uplink_proto::actions::ProcessStart;

pub struct ProcessClock;

impl ProcessClock {
    /// The start time of `pid` in the operating system's own unit (Windows creation time,
    /// Linux `/proc/<pid>/stat` ticks since boot), or `None` when the process is gone or cannot
    /// be inspected.
    #[cfg(windows)]
    pub fn start_of(pid: u32) -> Option<ProcessStart> {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: plain query calls on a handle that is closed before returning; the FILETIME
        // values are out parameters.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let (mut created, mut exited, mut kernel, mut user) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            let times = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
            let _ = CloseHandle(handle);
            times.ok()?;
            let ticks =
                (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
            (ticks != 0).then_some(ProcessStart::NativeTicks(ticks))
        }
    }

    #[cfg(not(windows))]
    pub fn start_of(pid: u32) -> Option<ProcessStart> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let stat = uplink_osops::proc_stat::ProcStat::parse(&text)?;
        Some(ProcessStart::NativeTicks(stat.start_ticks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_test_process_has_a_start_time() {
        assert!(matches!(
            ProcessClock::start_of(std::process::id()),
            Some(ProcessStart::NativeTicks(ticks)) if ticks > 0
        ));
    }

    #[test]
    fn an_unused_pid_has_none() {
        assert_eq!(ProcessClock::start_of(u32::MAX - 1), None);
    }
}
