//! Linux: verify `/proc/<pid>/stat` start time, bind a pidfd, verify again
//! (so the pidfd names the verified process), then signal through the pidfd.
//! Kernels before 5.3 have no `pidfd_open`; there the signal goes by PID
//! right after a fresh check, which leaves a window of microseconds in which
//! the PID could be reused.

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{kill_process, pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal};

use super::{ProcessError, TerminateMode, Termination};
use crate::proc_stat::{parse_boot_time, ProcStat};
use crate::start_time::{ObservedStart, StartTime};
use uplink_core::entity_policy::ProcessFacts;

const EXIT_POLL: Duration = Duration::from_millis(20);

pub struct ProcessHandle {
    pid: u32,
    pidfd: Option<OwnedFd>,
    start: ObservedStart,
    stat: ProcStat,
    exe_path: Option<String>,
}

impl ProcessHandle {
    /// Opens `pid` and confirms it is the process that started at
    /// `expected`; a mismatch fails `TargetChanged` without touching it.
    pub fn open(pid: u32, expected: StartTime) -> Result<Self, ProcessError> {
        let raw = Pid::from_raw(i32::try_from(pid).map_err(|_| ProcessError::NotFound)?)
            .ok_or(ProcessError::NotFound)?;
        let boot = std::fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|text| parse_boot_time(&text))
            .ok_or_else(|| ProcessError::Internal("boot time unavailable".into()))?;
        let ticks = rustix::param::clock_ticks_per_second();

        let stat = read_stat(pid)?;
        let start = ObservedStart::from_proc_ticks(stat.start_ticks, boot, ticks);
        if !start.matches(expected) {
            return Err(ProcessError::TargetChanged);
        }
        let pidfd = match pidfd_open(raw, PidfdFlags::empty()) {
            Ok(fd) => Some(fd),
            Err(Errno::NOSYS) => None,
            Err(Errno::SRCH) => return Err(ProcessError::NotFound),
            Err(error) => return Err(ProcessError::Internal(format!("pidfd_open: {error}"))),
        };
        // The PID may have been reused between the check and pidfd_open.
        let stat = read_stat(pid)?;
        if stat.start_ticks != start.native_ticks {
            return Err(ProcessError::TargetChanged);
        }
        let exe_path = std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        Ok(Self {
            pid,
            pidfd,
            start,
            stat,
            exe_path,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn start(&self) -> ObservedStart {
        self.start
    }

    /// Whether signals go through a pidfd (Linux 5.3+) rather than by PID.
    pub fn is_pidfd_bound(&self) -> bool {
        self.pidfd.is_some()
    }

    /// Facts for the entity policy. The caller sets `is_self_agent` and
    /// `is_self_app`.
    pub fn facts(&self) -> ProcessFacts {
        ProcessFacts {
            pid: self.pid,
            name: self.stat.comm.clone(),
            exe_path: self.exe_path.clone(),
            is_kernel_thread: self.stat.is_kernel_thread(),
            ..ProcessFacts::default()
        }
    }

    /// Graceful sends `SIGTERM` and returns `StillRunning` if the process is
    /// alive after `timeout`; Force sends `SIGKILL` and fails `Timeout` then.
    pub fn terminate(
        &self,
        mode: TerminateMode,
        timeout: Duration,
    ) -> Result<Termination, ProcessError> {
        let signal = match mode {
            TerminateMode::Graceful => Signal::TERM,
            TerminateMode::Force => Signal::KILL,
        };
        let sent = match &self.pidfd {
            Some(pidfd) => pidfd_send_signal(pidfd, signal),
            None => {
                if self.exited() {
                    return Ok(Termination::Exited);
                }
                let pid = Pid::from_raw(self.pid as i32).ok_or(ProcessError::NotFound)?;
                kill_process(pid, signal)
            }
        };
        match sent {
            Ok(()) => {}
            Err(Errno::SRCH) => return Ok(Termination::Exited),
            Err(Errno::PERM) => return Err(ProcessError::AccessDenied),
            Err(error) => return Err(ProcessError::Internal(format!("signal: {error}"))),
        }
        let deadline = Instant::now() + timeout;
        loop {
            if self.exited() {
                return Ok(Termination::Exited);
            }
            if Instant::now() >= deadline {
                return match mode {
                    TerminateMode::Graceful => Ok(Termination::StillRunning),
                    TerminateMode::Force => Err(ProcessError::Timeout),
                };
            }
            std::thread::sleep(EXIT_POLL);
        }
    }

    /// Gone, a zombie, or the PID now names another process.
    fn exited(&self) -> bool {
        match read_stat(self.pid) {
            Ok(stat) => stat.has_exited() || stat.start_ticks != self.start.native_ticks,
            Err(_) => true,
        }
    }
}

fn read_stat(pid: u32) -> Result<ProcStat, ProcessError> {
    let text =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| ProcessError::NotFound)?;
    let stat =
        ProcStat::parse(&text).ok_or_else(|| ProcessError::Internal("unreadable stat".into()))?;
    if stat.has_exited() {
        return Err(ProcessError::NotFound);
    }
    Ok(stat)
}
