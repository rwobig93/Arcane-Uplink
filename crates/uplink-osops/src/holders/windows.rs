//! Windows holder lookup through Restart Manager. Folders are walked without
//! following links and only their files are registered.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WIN32_ERROR};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows::Win32::System::RestartManager::{
    RmCritical, RmEndSession, RmGetList, RmRegisterResources, RmService, RmStartSession,
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::restart_manager::{
    query_batches, target_action, BatchPlanner, RestartManagerApi, RmEntry, TargetAction,
};
use super::{prefix_match, Holder, HolderKind, HolderLimit, HolderQuery, HolderReport};
use crate::path::SafeRoot;
use crate::start_time::StartTime;
use crate::win::{self, OpenSpec, OwnedHandle};

/// `RmGetList` is retried this often when the list grows between calls.
const LIST_ATTEMPTS: usize = 5;

struct WindowsRm;

impl RestartManagerApi for WindowsRm {
    fn start(&self) -> Result<u32, u32> {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: out parameters sized as documented.
        let status = unsafe { RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) };
        check(status).map(|()| session)
    }

    fn register(&self, session: u32, files: &[String]) -> Result<(), u32> {
        let wide: Vec<Vec<u16>> = files.iter().map(|file| win::wide(file)).collect();
        let pointers: Vec<PCWSTR> = wide.iter().map(|file| PCWSTR(file.as_ptr())).collect();
        // SAFETY: `wide` outlives the call that reads the pointers.
        check(unsafe { RmRegisterResources(session, Some(&pointers), None, None) })
    }

    fn get_list(&self, session: u32) -> Result<Vec<RmEntry>, u32> {
        let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
        for _ in 0..LIST_ATTEMPTS {
            let (mut needed, mut count, mut reasons) = (0u32, infos.len() as u32, 0u32);
            let buffer = if infos.is_empty() {
                None
            } else {
                Some(infos.as_mut_ptr())
            };
            // SAFETY: `count` is the buffer's length in elements.
            let status =
                unsafe { RmGetList(session, &mut needed, &mut count, buffer, &mut reasons) };
            match status.0 {
                0 => {
                    infos.truncate(count as usize);
                    return Ok(infos.iter().map(entry_of).collect());
                }
                win::ERROR_MORE_DATA => {
                    infos = vec![RM_PROCESS_INFO::default(); needed as usize + 4]
                }
                code => return Err(code),
            }
        }
        Err(win::ERROR_MORE_DATA)
    }

    fn end(&self, session: u32) {
        // SAFETY: ends a session this process started.
        let _ = unsafe { RmEndSession(session) };
    }
}

fn check(status: WIN32_ERROR) -> Result<(), u32> {
    if status.0 == 0 {
        Ok(())
    } else {
        Err(status.0)
    }
}

fn entry_of(info: &RM_PROCESS_INFO) -> RmEntry {
    let start = &info.Process.ProcessStartTime;
    let service = win::from_wide(&info.strServiceShortName);
    RmEntry {
        pid: info.Process.dwProcessId,
        start_filetime: (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime),
        app_name: win::from_wide(&info.strAppName),
        service: (info.ApplicationType == RmService && !service.is_empty()).then_some(service),
        critical: info.ApplicationType == RmCritical,
    }
}

pub(super) fn find(query: &HolderQuery, cancel: &AtomicBool) -> HolderReport {
    let mut report = HolderReport::default();
    let mut planner = BatchPlanner::new(query.file_cap());
    for path in query.paths() {
        if planner.is_full() || cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(root) = SafeRoot::open(path) else {
            continue;
        };
        match target_action(root.kind()) {
            TargetAction::Register => {
                planner.add_file(path.as_str().to_string(), None);
            }
            TargetAction::Walk => walk_files(&root, &mut planner, cancel),
            TargetAction::Skip => {}
        }
    }
    report.scanned_files = planner.file_count() as u64;
    report.truncated = planner.truncated();
    let registered: Vec<String> = query
        .paths()
        .iter()
        .map(|p| p.as_str().to_string())
        .collect();

    let outcome = query_batches(&WindowsRm, &planner.into_batches(), cancel);
    for merged in outcome.holders {
        let exe_path = image_path(merged.entry.pid);
        let maps_target = exe_path.as_deref().is_some_and(|exe| {
            registered
                .iter()
                .any(|target| prefix_match(exe, target, true))
        });
        let name = exe_path
            .as_deref()
            .and_then(|exe| exe.rsplit('\\').next())
            .map(str::to_string)
            .unwrap_or_else(|| merged.entry.app_name.clone());
        report.holders.push(Holder {
            pid: merged.entry.pid,
            start: StartTime::NativeTicks(merged.entry.start_filetime),
            name,
            exe_path,
            user: None,
            services: merged.services,
            kind: if maps_target {
                HolderKind::MappedImage
            } else {
                HolderKind::OpenFile
            },
            paths: merged.paths,
            critical: merged.entry.critical,
        });
    }

    report.limits.push(HolderLimit::FolderBrowsingNotDetected);
    if !is_elevated() {
        report.limits.push(HolderLimit::OtherUsersMayBeHidden);
    }
    if report.truncated {
        report.limits.push(HolderLimit::FileCap {
            cap: query.file_cap() as u64,
        });
    }
    if outcome.failed_files > 0 {
        report.limits.push(HolderLimit::LookupFailed {
            files: outcome.failed_files,
        });
    }
    report
}

/// Adds every file below a verified folder, without following links.
fn walk_files(root: &SafeRoot, planner: &mut BatchPlanner, cancel: &AtomicBool) {
    let folder = root.path().as_str().to_string();
    let Ok(start) = open_listing(&root.parent, &root.name) else {
        return;
    };
    let mut stack: Vec<(OwnedHandle, String)> = vec![(start, folder.clone())];
    while let Some((listing, path)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entries) = win::read_dir(&listing) else {
            continue;
        };
        for entry in entries {
            let child = format!("{path}\\{}", String::from_utf16_lossy(&entry.name));
            if entry.is_name_surrogate() {
                continue;
            }
            if entry.is_directory() {
                if let Ok(handle) = open_listing(&listing, &entry.name) {
                    stack.push((handle, child));
                }
            } else if !planner.add_file(child, Some(&folder)) {
                return;
            }
        }
    }
}

fn open_listing(parent: &OwnedHandle, name: &[u16]) -> Result<OwnedHandle, u32> {
    let handle = win::nt_open(
        Some(parent.raw()),
        name,
        OpenSpec {
            access: FILE_READ_ATTRIBUTES,
            directory: false,
        },
    )?;
    let (attributes, tag) = win::attribute_tag(&handle)?;
    if attributes & win::ATTR_REPARSE_POINT != 0 && win::is_name_surrogate(tag) {
        return Err(win::ERROR_DIRECTORY);
    }
    win::open_for_listing(&handle)
}

fn image_path(pid: u32) -> Option<String> {
    // SAFETY: no pointers are passed.
    let handle = OwnedHandle::new(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?,
    );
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

fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo handle needs no closing; the token is closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let token = OwnedHandle::new(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    // SAFETY: the struct and its size are passed together.
    let ok = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}
