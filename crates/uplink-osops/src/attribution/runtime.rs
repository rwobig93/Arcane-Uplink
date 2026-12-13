//! The live state of one service: running or not, the process that runs it
//! and whether that process hosts other services too. Read when a menu opens,
//! so each query is short and bounded.

use super::services::ServiceLocations;

/// How long a Linux query may take before it is abandoned.
#[cfg(target_os = "linux")]
pub const RUNTIME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Running,
    Stopped,
    /// Starting, stopping, pausing or failed: neither Start nor Stop is a safe offer.
    Changing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceRuntime {
    pub state: RunState,
    /// The process that runs the service while it runs.
    pub pid: Option<u32>,
    /// The process also hosts other services (a shared Windows host).
    pub shared_host: bool,
}

impl ServiceRuntime {
    /// From the fields of a Windows `SERVICE_STATUS_PROCESS`.
    pub fn from_windows_status(current_state: u32, process_id: u32, service_type: u32) -> Self {
        const SERVICE_STOPPED: u32 = 1;
        const SERVICE_RUNNING: u32 = 4;
        const SERVICE_WIN32_SHARE_PROCESS: u32 = 0x20;
        let state = match current_state {
            SERVICE_STOPPED => RunState::Stopped,
            SERVICE_RUNNING => RunState::Running,
            _ => RunState::Changing,
        };
        Self {
            state,
            pid: (process_id != 0).then_some(process_id),
            shared_host: service_type & SERVICE_WIN32_SHARE_PROCESS != 0,
        }
    }

    /// From `systemctl show --property ActiveState,MainPID` output.
    pub fn from_systemctl(output: &str) -> Option<Self> {
        let mut active = None;
        let mut pid = None;
        for line in output.lines() {
            match line.split_once('=') {
                Some(("ActiveState", value)) => active = Some(value.trim()),
                Some(("MainPID", value)) => pid = value.trim().parse::<u32>().ok(),
                _ => {}
            }
        }
        let state = match active? {
            "active" => RunState::Running,
            "inactive" => RunState::Stopped,
            _ => RunState::Changing,
        };
        Some(Self {
            state,
            pid: pid.filter(|pid| *pid != 0),
            shared_host: false,
        })
    }
}

impl ServiceLocations {
    /// The live state of one service, or `None` when it cannot be read.
    /// Blocking, and short: Windows asks the service manager, Linux asks
    /// systemd with a one second limit.
    pub fn runtime(name: &str) -> Option<ServiceRuntime> {
        #[cfg(windows)]
        {
            windows_runtime(name)
        }
        #[cfg(target_os = "linux")]
        {
            linux_runtime(name)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = name;
            None
        }
    }
}

#[cfg(windows)]
fn windows_runtime(name: &str) -> Option<ServiceRuntime> {
    use windows::core::HSTRING;
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_MANAGER_CONNECT,
        SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_STATUS_PROCESS,
    };

    // SAFETY: every handle opened here is closed before returning, and the
    // status buffer is a properly sized, writable SERVICE_STATUS_PROCESS.
    unsafe {
        let manager = OpenSCManagerW(None, None, SC_MANAGER_CONNECT).ok()?;
        let service = OpenServiceW(manager, &HSTRING::from(name), SERVICE_QUERY_STATUS);
        let result = service.ok().and_then(|service| {
            let mut status = SERVICE_STATUS_PROCESS::default();
            let buffer = std::slice::from_raw_parts_mut(
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
            );
            let queried =
                QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, Some(buffer), &mut 0);
            let _ = CloseServiceHandle(service);
            queried.ok().map(|()| {
                ServiceRuntime::from_windows_status(
                    status.dwCurrentState.0,
                    status.dwProcessId,
                    status.dwServiceType.0,
                )
            })
        });
        let _ = CloseServiceHandle(manager);
        result
    }
}

#[cfg(target_os = "linux")]
fn linux_runtime(name: &str) -> Option<ServiceRuntime> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
        return None;
    }
    let unit = if name.contains('.') {
        name.to_owned()
    } else {
        format!("{name}.service")
    };
    let mut child = Command::new("systemctl")
        .args([
            "show",
            "--no-pager",
            "--property",
            "ActiveState,MainPID",
            &unit,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < RUNTIME_TIMEOUT => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    ServiceRuntime::from_systemctl(&output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_status_maps_state_pid_and_sharing() {
        let running = ServiceRuntime::from_windows_status(4, 812, 0x20);
        assert_eq!(running.state, RunState::Running);
        assert_eq!(running.pid, Some(812));
        assert!(running.shared_host);

        let stopped = ServiceRuntime::from_windows_status(1, 0, 0x10);
        assert_eq!(stopped.state, RunState::Stopped);
        assert_eq!(stopped.pid, None);
        assert!(!stopped.shared_host);

        assert_eq!(
            ServiceRuntime::from_windows_status(2, 0, 0x10).state,
            RunState::Changing
        );
    }

    #[test]
    fn systemctl_output_maps_state_and_main_pid() {
        let running = ServiceRuntime::from_systemctl("ActiveState=active\nMainPID=4242\n").unwrap();
        assert_eq!(running.state, RunState::Running);
        assert_eq!(running.pid, Some(4242));

        let stopped = ServiceRuntime::from_systemctl("MainPID=0\nActiveState=inactive\n").unwrap();
        assert_eq!(stopped.state, RunState::Stopped);
        assert_eq!(stopped.pid, None);

        let failed = ServiceRuntime::from_systemctl("ActiveState=failed\nMainPID=0\n").unwrap();
        assert_eq!(failed.state, RunState::Changing);

        assert!(ServiceRuntime::from_systemctl("nothing useful").is_none());
    }
}
