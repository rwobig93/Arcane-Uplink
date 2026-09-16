//! svchost.exe service attribution via
//! `EnumServicesStatusExW(SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_ACTIVE)`
//! keyed by hosting PID (spike 0-3). Needs only `SC_MANAGER_ENUMERATE_SERVICE`,
//! so it works unelevated.
//!
//! Limitation (spike 0-3): a shared `svchost -k` group returns every service
//! in that process, not the one owning a connection. The undocumented
//! `I_QueryTagInformation` tag lookup is not used.

use std::collections::HashMap;

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_MORE_DATA;
use windows::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_ACTIVE, SERVICE_WIN32,
};

use crate::error::SourceError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEntry {
    pub name: String,
    pub pid: u32,
}

/// Hosting PID -> running service names (sorted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceMap {
    by_pid: HashMap<u32, Vec<String>>,
}

impl ServiceMap {
    /// Entries with `pid == 0` (stopped services) are ignored.
    pub fn from_entries(entries: impl IntoIterator<Item = ServiceEntry>) -> Self {
        let mut by_pid: HashMap<u32, Vec<String>> = HashMap::new();
        for entry in entries {
            if entry.pid == 0 || entry.name.is_empty() {
                continue;
            }
            by_pid.entry(entry.pid).or_default().push(entry.name);
        }
        for names in by_pid.values_mut() {
            names.sort_by_key(|name| name.to_ascii_lowercase());
            names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        }
        Self { by_pid }
    }

    /// Snapshot of the running services on this machine.
    pub fn load() -> Result<Self, SourceError> {
        Ok(Self::from_entries(enumerate_active_services()?))
    }

    pub fn services(&self, pid: u32) -> &[String] {
        self.by_pid.get(&pid).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Service name used for `AppIdentity::windows_service`: the service
    /// itself for an own-process service, or the sorted group joined with
    /// `+` for a shared svchost group.
    pub fn identity_service(&self, pid: u32) -> Option<String> {
        let services = self.services(pid);
        (!services.is_empty()).then(|| services.join("+"))
    }

    pub fn len(&self) -> usize {
        self.by_pid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_pid.is_empty()
    }
}

struct ScmHandle(SC_HANDLE);

impl Drop for ScmHandle {
    fn drop(&mut self) {
        // SAFETY: valid SCM handle from `OpenSCManagerW`.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

/// Every active Win32 service with its hosting PID.
pub fn enumerate_active_services() -> Result<Vec<ServiceEntry>, SourceError> {
    // SAFETY: plain Win32 call; the handle is closed by `ScmHandle`.
    let scm =
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) }
            .map(ScmHandle)
            .map_err(|err| SourceError::Unavailable(format!("OpenSCManagerW: {err}")))?;

    let mut out = Vec::new();
    let mut resume: u32 = 0;
    // u64 storage keeps the returned structs aligned.
    let mut buf: Vec<u64> = vec![0; 16 * 1024];
    for _ in 0..64 {
        let mut needed: u32 = 0;
        let mut returned: u32 = 0;
        // SAFETY: the byte view covers exactly `buf`'s allocation.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), buf.len() * 8) };
        // SAFETY: valid handle, buffer and out pointers.
        let result = unsafe {
            EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_ACTIVE,
                Some(bytes),
                &mut needed,
                &mut returned,
                Some(&mut resume),
                PCWSTR::null(),
            )
        };
        // SAFETY: on success or ERROR_MORE_DATA the buffer starts with
        // `returned` ENUM_SERVICE_STATUS_PROCESSW entries whose strings point
        // into the same buffer.
        let entries = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                returned as usize,
            )
        };
        for entry in entries {
            let pid = entry.ServiceStatusProcess.dwProcessId;
            if pid == 0 || entry.lpServiceName.is_null() {
                continue;
            }
            // SAFETY: non-null, NUL-terminated string inside `buf`.
            if let Ok(name) = unsafe { entry.lpServiceName.to_string() } {
                out.push(ServiceEntry { name, pid });
            }
        }
        match result {
            Ok(()) => return Ok(out),
            Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => {
                if returned == 0 {
                    let words = (needed as usize).div_ceil(8).max(buf.len() * 2);
                    buf = vec![0; words];
                }
            }
            Err(err) => {
                return Err(SourceError::Io(format!("EnumServicesStatusExW: {err}")));
            }
        }
    }
    Err(SourceError::Io(
        "EnumServicesStatusExW: too many continuation calls".into(),
    ))
}
