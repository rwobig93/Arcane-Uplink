//! Process identity: image path + start time, via `OpenProcess` +
//! `QueryFullProcessImageNameW` + `GetProcessTimes`.
//!
//! Used both for the plain PID -> app mapping and, combined with `svc.rs`,
//! for the svchost.exe -> hosted-service mapping. Also feeds the "app
//! identity stability" observation (step 11 of the spike plan): image path +
//! pid + start time is the tuple we'd want to hand to a future WFP
//! application-identity feature.

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

#[derive(Debug, Clone, Serialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub image_path: Option<String>,
    /// FILETIME (100ns ticks since 1601-01-01) as a single u64, or None if unavailable.
    pub start_time_filetime: Option<u64>,
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

pub fn identity_for_pid(pid: u32) -> ProcessIdentity {
    let mut identity = ProcessIdentity {
        pid,
        image_path: None,
        start_time_filetime: None,
    };

    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return identity;
        };

        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            identity.image_path = Some(String::from_utf16_lossy(&buf[..len as usize]));
        }

        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
            identity.start_time_filetime = Some(filetime_to_u64(creation));
        }

        let _ = CloseHandle(handle);
    }

    identity
}
