//! Windows: `OpenProcess` once, verify the creation time on that handle,
//! then terminate and wait on the same handle.

use std::time::Duration;

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{FILETIME, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    GetProcessTimes, IsProcessCritical, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

use super::{ProcessError, TerminateMode, Termination, GRACEFUL_UNSUPPORTED};
use crate::start_time::{ObservedStart, StartTime};
use crate::win::{self, OwnedHandle};
use uplink_core::entity_policy::ProcessFacts;

pub struct ProcessHandle {
    pid: u32,
    handle: OwnedHandle,
    start: ObservedStart,
    exe_path: Option<String>,
    critical: Option<bool>,
}

impl ProcessHandle {
    /// Opens `pid` and confirms it is the process that started at
    /// `expected`; a mismatch fails `TargetChanged` without touching it.
    pub fn open(pid: u32, expected: StartTime) -> Result<Self, ProcessError> {
        let handle = match open(
            pid,
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        ) {
            Ok(handle) => handle,
            Err(win::ERROR_ACCESS_DENIED) => {
                // Report a reused PID as such even when ending it is not allowed.
                let query = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)
                    .map_err(open_error)?;
                verify(&query, expected)?;
                return Err(ProcessError::AccessDenied);
            }
            Err(code) => return Err(open_error(code)),
        };
        let start = verify(&handle, expected)?;
        let exe_path = image_path(&handle);
        let mut critical = BOOL::default();
        // SAFETY: an out parameter on a live handle.
        let critical = unsafe { IsProcessCritical(handle.raw(), &mut critical) }
            .ok()
            .map(|()| critical.as_bool());
        Ok(Self {
            pid,
            handle,
            start,
            exe_path,
            critical,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn start(&self) -> ObservedStart {
        self.start
    }

    /// Facts for the entity policy. The caller sets `is_self_agent` and
    /// `is_self_app`.
    pub fn facts(&self) -> ProcessFacts {
        let name = self
            .exe_path
            .as_deref()
            .and_then(|path| path.rsplit('\\').next())
            .unwrap_or_default()
            .to_string();
        ProcessFacts {
            pid: self.pid,
            name,
            exe_path: self.exe_path.clone(),
            is_critical_flag: self.critical,
            ..ProcessFacts::default()
        }
    }

    /// Windows has no graceful request for an arbitrary process, so
    /// `Graceful` fails `Unsupported` rather than silently forcing.
    pub fn terminate(
        &self,
        mode: TerminateMode,
        timeout: Duration,
    ) -> Result<Termination, ProcessError> {
        if mode == TerminateMode::Graceful {
            return Err(ProcessError::Unsupported(GRACEFUL_UNSUPPORTED));
        }
        if self.has_exited(Duration::ZERO) {
            return Ok(Termination::Exited);
        }
        // SAFETY: a live handle with PROCESS_TERMINATE.
        if let Err(error) = unsafe { TerminateProcess(self.handle.raw(), 1) } {
            if self.has_exited(Duration::ZERO) {
                return Ok(Termination::Exited);
            }
            return Err(match win::win32_of(&error) {
                win::ERROR_ACCESS_DENIED => ProcessError::AccessDenied,
                code => ProcessError::Internal(format!("TerminateProcess failed with {code}")),
            });
        }
        if self.has_exited(timeout) {
            Ok(Termination::Exited)
        } else {
            Err(ProcessError::Timeout)
        }
    }

    fn has_exited(&self, wait: Duration) -> bool {
        let millis = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: a live handle with SYNCHRONIZE.
        let result = unsafe { WaitForSingleObject(self.handle.raw(), millis) };
        result == WAIT_OBJECT_0
    }
}

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<OwnedHandle, u32> {
    // SAFETY: no pointers are passed.
    unsafe { OpenProcess(access, false, pid) }
        .map(OwnedHandle::new)
        .map_err(|error| win::win32_of(&error))
}

fn open_error(code: u32) -> ProcessError {
    match code {
        win::ERROR_INVALID_PARAMETER => ProcessError::NotFound,
        win::ERROR_ACCESS_DENIED => ProcessError::AccessDenied,
        other => ProcessError::Internal(format!("OpenProcess failed with {other}")),
    }
}

fn verify(handle: &OwnedHandle, expected: StartTime) -> Result<ObservedStart, ProcessError> {
    // SAFETY: a live handle with SYNCHRONIZE.
    if unsafe { WaitForSingleObject(handle.raw(), 0) } == WAIT_OBJECT_0 {
        return Err(ProcessError::NotFound);
    }
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four out parameters on a live handle.
    unsafe {
        GetProcessTimes(
            handle.raw(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .map_err(|error| ProcessError::Internal(format!("GetProcessTimes failed: {error}")))?;
    let filetime = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let observed = ObservedStart::from_filetime(filetime);
    if observed.matches(expected) {
        Ok(observed)
    } else {
        Err(ProcessError::TargetChanged)
    }
}

fn image_path(handle: &OwnedHandle) -> Option<String> {
    let mut buffer = vec![0u16; 32_768];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer and its length in characters are passed together.
    unsafe {
        QueryFullProcessImageNameW(
            handle.raw(),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}
