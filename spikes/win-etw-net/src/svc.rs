//! svchost.exe service attribution (step 7 of the spike plan).
//!
//! We investigated `I_QueryTagInformation` (used by Process Hacker / Task
//! Manager to resolve a specific service *tag* within a `svchost -k` group to
//! one service). It is an **undocumented, ordinal-only export of
//! `advapi32.dll`** (no header, no `windows`-crate binding, no stable
//! signature guarantee across Windows builds) - see the results doc for why
//! we did not wire it up in this throwaway spike (safety/undocumented-API
//! risk for a fallback path, not proportional to a spike's effort budget).
//!
//! Implemented instead: the documented fallback named in the plan -
//! `EnumServicesStatusExW` cross-referenced by `dwProcessId`. This resolves
//! "which service(s) run in this PID" but, for a shared `svchost -k` group,
//! returns *all* services hosted in that process, not the one that owns a
//! specific connection/thread - see accuracy notes in the results doc.

use serde::Serialize;
use windows::core::PWSTR;
use windows::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
    SC_ENUM_PROCESS_INFO, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_ACTIVE, SERVICE_WIN32,
};

#[derive(Debug, Clone, Serialize)]
pub struct ServiceHit {
    pub service_name: String,
    pub display_name: String,
}

/// Returns every Win32 service currently hosted in the given process id, via
/// one `EnumServicesStatusExW` call (bytes-needed probe, then a real call)
/// filtered client-side by `lpServiceStatusProcess.dwProcessId`.
pub fn services_for_pid(pid: u32) -> Vec<ServiceHit> {
    unsafe {
        let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_ENUMERATE_SERVICE) else {
            return Vec::new();
        };

        let mut bytes_needed: u32 = 0;
        let mut services_returned: u32 = 0;
        let mut resume_handle: u32 = 0;

        // First call: figure out how large a buffer we need.
        let _ = EnumServicesStatusExW(
            scm,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_ACTIVE,
            None,
            &mut bytes_needed,
            &mut services_returned,
            Some(&mut resume_handle),
            None,
        );

        let mut buf = vec![0u8; bytes_needed as usize];
        let ok = EnumServicesStatusExW(
            scm,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_ACTIVE,
            Some(&mut buf),
            &mut bytes_needed,
            &mut services_returned,
            Some(&mut resume_handle),
            None,
        );

        let _ = CloseServiceHandle(scm);

        if ok.is_err() {
            return Vec::new();
        }

        let entries = std::slice::from_raw_parts(
            buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW,
            services_returned as usize,
        );

        entries
            .iter()
            .filter(|e| e.ServiceStatusProcess.dwProcessId == pid)
            .map(|e| ServiceHit {
                service_name: pwstr_to_string(e.lpServiceName),
                display_name: pwstr_to_string(e.lpDisplayName),
            })
            .collect()
    }
}

unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    p.to_string().unwrap_or_default()
}
