//! The live [`ScmApi`]: every call opens the Service Control Manager and the
//! service with only the rights it needs, and closes both handles on drop.

use std::time::Duration;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, EnumDependentServicesW, EnumServicesStatusExW,
    OpenSCManagerW, OpenServiceW, QueryServiceConfigW, QueryServiceStatusEx, StartServiceW,
    ENUM_SERVICE_STATUSW, ENUM_SERVICE_STATUS_PROCESSW, QUERY_SERVICE_CONFIGW,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
    SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_STOP, SERVICE_ACTIVE, SERVICE_CONTROL_STOP,
    SERVICE_DISABLED, SERVICE_ENUMERATE_DEPENDENTS, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS,
    SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_WIN32,
};

use super::errors::{ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA};
use super::service::{RunState, ScmApi, ServiceConfig, ServiceStatus};

/// A service or manager handle closed on drop.
struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenSCManagerW or OpenServiceW and is
        // closed exactly once.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn win32_code(error: &windows::core::Error) -> u32 {
    let hresult = error.code().0 as u32;
    // HRESULT_FROM_WIN32 puts the Win32 code in the low word.
    if hresult & 0xFFFF_0000 == 0x8007_0000 {
        hresult & 0xFFFF
    } else {
        hresult
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads a NUL-terminated string the SCM wrote into one of our buffers.
///
/// # Safety
/// `text` must be null or point at a NUL-terminated UTF-16 string that
/// outlives the call.
unsafe fn read_wide(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    unsafe { text.to_string() }.ok()
}

/// A byte buffer aligned for the pointer-bearing structures the SCM writes.
struct AlignedBuffer(Vec<u64>);

impl AlignedBuffer {
    fn with_bytes(bytes: u32) -> Self {
        Self(vec![0u64; (bytes as usize).div_ceil(8).max(1)])
    }

    fn len(&self) -> u32 {
        u32::try_from(self.0.len() * 8).unwrap_or(u32::MAX)
    }

    fn bytes(&mut self) -> &mut [u8] {
        let len = self.0.len() * 8;
        // SAFETY: the same allocation viewed as bytes; u8 has no alignment.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast::<u8>(), len) }
    }

    fn ptr<T>(&mut self) -> *mut T {
        self.0.as_mut_ptr().cast::<T>()
    }
}

pub(crate) struct LiveScm;

impl LiveScm {
    fn manager() -> Result<ScHandle, u32> {
        // SAFETY: null machine and database names select the local SCM.
        unsafe {
            OpenSCManagerW(
                PCWSTR::null(),
                PCWSTR::null(),
                SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
            )
        }
        .map(ScHandle)
        .map_err(|error| win32_code(&error))
    }

    fn open(name: &str, access: u32) -> Result<(ScHandle, ScHandle), u32> {
        let manager = Self::manager()?;
        let name = wide(name);
        // SAFETY: a live manager handle and a NUL-terminated name.
        let service = unsafe { OpenServiceW(manager.0, PCWSTR(name.as_ptr()), access) }
            .map(ScHandle)
            .map_err(|error| win32_code(&error))?;
        Ok((manager, service))
    }
}

impl ScmApi for LiveScm {
    fn status(&self, name: &str) -> Result<ServiceStatus, u32> {
        let (_manager, service) = Self::open(name, SERVICE_QUERY_STATUS)?;
        query_status(&service)
    }

    fn config(&self, name: &str) -> Result<ServiceConfig, u32> {
        let (_manager, service) = Self::open(name, SERVICE_QUERY_CONFIG)?;
        let mut needed = 0u32;
        // SAFETY: a size query with no buffer.
        match unsafe { QueryServiceConfigW(service.0, None, 0, &mut needed) } {
            Ok(()) => return Ok(ServiceConfig::default()),
            Err(error) if win32_code(&error) == ERROR_INSUFFICIENT_BUFFER => {}
            Err(error) => return Err(win32_code(&error)),
        }
        let mut buffer = AlignedBuffer::with_bytes(needed);
        let config = buffer.ptr::<QUERY_SERVICE_CONFIGW>();
        // SAFETY: the buffer is at least `needed` bytes and aligned for the
        // structure; its strings point into the same buffer.
        unsafe { QueryServiceConfigW(service.0, Some(config), buffer.len(), &mut needed) }
            .map_err(|error| win32_code(&error))?;
        // SAFETY: filled in by the successful call above.
        let config = unsafe { &*config };
        Ok(ServiceConfig {
            // SAFETY: points into `buffer`, which is still alive.
            display_name: unsafe { read_wide(config.lpDisplayName) },
            disabled: config.dwStartType == SERVICE_DISABLED,
        })
    }

    fn active_dependents(&self, name: &str) -> Result<Vec<String>, u32> {
        let (_manager, service) = Self::open(name, SERVICE_ENUMERATE_DEPENDENTS)?;
        let (mut needed, mut count) = (0u32, 0u32);
        // SAFETY: a size query with no buffer.
        match unsafe {
            EnumDependentServicesW(service.0, SERVICE_ACTIVE, None, 0, &mut needed, &mut count)
        } {
            // No dependents at all.
            Ok(()) => return Ok(Vec::new()),
            Err(error) if win32_code(&error) == ERROR_MORE_DATA => {}
            Err(error) => return Err(win32_code(&error)),
        }
        let mut buffer = AlignedBuffer::with_bytes(needed);
        let entries = buffer.ptr::<ENUM_SERVICE_STATUSW>();
        // SAFETY: the buffer is at least `needed` bytes and aligned for the
        // entries; their strings point into the same buffer.
        unsafe {
            EnumDependentServicesW(
                service.0,
                SERVICE_ACTIVE,
                Some(entries),
                buffer.len(),
                &mut needed,
                &mut count,
            )
        }
        .map_err(|error| win32_code(&error))?;
        // SAFETY: the call wrote `count` entries at the start of the buffer.
        let entries = unsafe { std::slice::from_raw_parts(entries, count as usize) };
        Ok(entries
            .iter()
            // SAFETY: the names point into `buffer`, which is still alive.
            .filter_map(|entry| unsafe { read_wide(entry.lpServiceName) })
            .collect())
    }

    fn stop(&self, name: &str) -> Result<(), u32> {
        let (_manager, service) = Self::open(name, SERVICE_STOP | SERVICE_QUERY_STATUS)?;
        let mut status = SERVICE_STATUS::default();
        // SAFETY: a live handle with SERVICE_STOP and an out parameter.
        unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) }
            .map_err(|error| win32_code(&error))
    }

    fn start(&self, name: &str) -> Result<(), u32> {
        let (_manager, service) = Self::open(name, SERVICE_START)?;
        // SAFETY: a live handle with SERVICE_START and no arguments.
        unsafe { StartServiceW(service.0, None) }.map_err(|error| win32_code(&error))
    }

    fn hosted_by(&self, pid: u32) -> Result<Vec<String>, u32> {
        let manager = Self::manager()?;
        let mut hosted = Vec::new();
        let mut resume = 0u32;
        let mut buffer = AlignedBuffer::with_bytes(64 * 1024);
        loop {
            let (mut needed, mut count) = (0u32, 0u32);
            // SAFETY: the buffer and its length go together; entries and
            // their strings are written into it.
            let result = unsafe {
                EnumServicesStatusExW(
                    manager.0,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_ACTIVE,
                    Some(buffer.bytes()),
                    &mut needed,
                    &mut count,
                    Some(&mut resume),
                    PCWSTR::null(),
                )
            };
            let more = match result {
                Ok(()) => false,
                Err(error) if win32_code(&error) == ERROR_MORE_DATA => true,
                Err(error) => return Err(win32_code(&error)),
            };
            let entries = buffer.ptr::<ENUM_SERVICE_STATUS_PROCESSW>();
            // SAFETY: the call wrote `count` entries at the start of the buffer.
            let entries = unsafe { std::slice::from_raw_parts(entries, count as usize) };
            hosted.extend(
                entries
                    .iter()
                    .filter(|entry| entry.ServiceStatusProcess.dwProcessId == pid)
                    // SAFETY: the names point into `buffer`, still alive.
                    .filter_map(|entry| unsafe { read_wide(entry.lpServiceName) }),
            );
            if !more {
                return Ok(hosted);
            }
            if count == 0 {
                // Nothing fitted: grow to what the SCM asked for.
                buffer = AlignedBuffer::with_bytes(needed.max(buffer.len() * 2));
            }
        }
    }
}

fn query_status(service: &ScHandle) -> Result<ServiceStatus, u32> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0u32;
    // SAFETY: the structure viewed as its own bytes for the out parameter.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
            std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
        )
    };
    // SAFETY: a live handle with SERVICE_QUERY_STATUS.
    unsafe { QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(bytes), &mut needed) }
        .map_err(|error| win32_code(&error))?;
    Ok(ServiceStatus {
        state: RunState::from_raw(status.dwCurrentState.0),
        accepts_stop: status.dwControlsAccepted & SERVICE_ACCEPT_STOP != 0,
        wait_hint: Duration::from_millis(u64::from(status.dwWaitHint)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only calls against a service every Windows install has.
    #[test]
    fn the_live_scm_reads_a_built_in_service_without_changing_it() {
        let scm = LiveScm;
        let status = scm.status("EventLog").expect("EventLog status");
        assert_eq!(status.state, RunState::Running);
        let config = scm.config("EventLog").expect("EventLog config");
        assert!(config.display_name.is_some());
        assert!(scm.active_dependents("EventLog").is_ok());
        assert_eq!(
            scm.status("arcane-uplink-no-such-service").unwrap_err(),
            super::super::errors::ERROR_SERVICE_DOES_NOT_EXIST
        );
    }
}
