//! Windows: local volumes from the volume APIs (every mount path, including
//! folder mounts) plus mapped network drives, which those APIs do not
//! return. Space and network file system queries run on probe threads.

use std::time::Duration;

use windows::core::PWSTR;
use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
use windows::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW, GetVolumePathNamesForVolumeNameW,
};

use super::{
    apply_outcome, mapped_drives, sort_volumes, ProbeResult, Space, Volume, VolumeId, VolumeKind,
    VolumeList, VolumeState, Volumes,
};
use crate::env::HostPathEnv;
use crate::win;

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;
const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

pub(super) fn list(volumes: &Volumes, timeout: Duration) -> VolumeList {
    let system_drive = HostPathEnv::system()
        .system_root
        .and_then(|root| root.get(..2).map(str::to_ascii_uppercase))
        .unwrap_or_else(|| "C:".to_string());
    let mut list = VolumeList::default();
    let mut probes: Vec<(String, super::Probe)> = Vec::new();

    for guid in volume_guids() {
        let paths = mount_paths(&guid);
        if paths.is_empty() {
            list.hidden_volumes += 1;
            continue;
        }
        let wide_guid = win::wide(&guid);
        // SAFETY: a NUL-terminated path.
        let kind = kind_of(unsafe { GetDriveTypeW(win::pcwstr(&wide_guid)) });
        let info = volume_information(&guid);
        let is_system = paths
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&format!("{system_drive}\\")));
        let mut volume = Volume {
            id: VolumeId(match &info {
                Some(info) => format!("{guid}#{:08X}", info.serial),
                None => guid.clone(),
            }),
            label: info.as_ref().and_then(|i| i.label.clone()),
            scan_roots: vec![paths[0].clone()],
            mount_paths: paths,
            fs_type: info.as_ref().map(|i| i.fs_type.clone()).unwrap_or_default(),
            kind,
            total_bytes: 0,
            free_bytes: 0,
            available_to_user_bytes: 0,
            is_system,
            read_only: info
                .as_ref()
                .is_some_and(|i| i.flags & FILE_READ_ONLY_VOLUME != 0),
            state: VolumeState::NotResponding,
        };
        if info.is_none() {
            let reason = match kind {
                VolumeKind::Removable | VolumeKind::Optical => "No disc or card is inserted.",
                _ => "The drive is not ready.",
            };
            volume.state = VolumeState::Unavailable {
                reason: reason.to_string(),
            };
            list.volumes.push(volume);
            continue;
        }
        let key = volume.id.0.clone();
        probes.push((key, Box::new(move || space_of(&guid, false))));
        list.volumes.push(volume);
    }

    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    let drive_type = |letter: char| {
        let root = win::wide(&format!("{letter}:\\"));
        // SAFETY: a NUL-terminated path.
        unsafe { GetDriveTypeW(win::pcwstr(&root)) }
    };
    for drive in mapped_drives(mask, &drive_type, &remote_name) {
        let root = format!("{}:\\", drive.letter);
        let id = format!(
            "net:{}",
            drive.remote.clone().unwrap_or_else(|| root.clone())
        );
        let probe_root = root.clone();
        probes.push((id.clone(), Box::new(move || space_of(&probe_root, true))));
        list.volumes.push(Volume {
            id: VolumeId(id),
            label: drive.remote,
            mount_paths: vec![root.clone()],
            scan_roots: vec![root],
            fs_type: String::new(),
            kind: VolumeKind::Network,
            total_bytes: 0,
            free_bytes: 0,
            available_to_user_bytes: 0,
            is_system: false,
            read_only: false,
            state: VolumeState::NotResponding,
        });
    }

    let ids: Vec<String> = probes.iter().map(|(key, _)| key.clone()).collect();
    let outcomes = volumes.run_probes(probes, timeout);
    for (id, outcome) in ids.iter().zip(outcomes) {
        if let Some(volume) = list.volumes.iter_mut().find(|v| &v.id.0 == id) {
            apply_outcome(volume, outcome);
        }
    }
    sort_volumes(&mut list.volumes);
    list
}

fn kind_of(drive_type: u32) -> VolumeKind {
    match drive_type {
        DRIVE_FIXED => VolumeKind::Fixed,
        DRIVE_REMOVABLE => VolumeKind::Removable,
        super::DRIVE_REMOTE => VolumeKind::Network,
        DRIVE_CDROM => VolumeKind::Optical,
        DRIVE_RAMDISK => VolumeKind::Virtual,
        _ => VolumeKind::Other,
    }
}

fn volume_guids() -> Vec<String> {
    let mut guids = Vec::new();
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer length is passed with the buffer.
    let Ok(find) = (unsafe { FindFirstVolumeW(&mut buffer) }) else {
        return guids;
    };
    loop {
        guids.push(win::from_wide(&buffer));
        // SAFETY: as above, on the open search handle.
        if unsafe { FindNextVolumeW(find, &mut buffer) }.is_err() {
            break;
        }
    }
    // SAFETY: closes the search handle opened above.
    let _ = unsafe { FindVolumeClose(find) };
    guids
}

/// Every mount path of a volume, drive letters first, folder mounts
/// without their trailing backslash.
fn mount_paths(guid: &str) -> Vec<String> {
    let wide_guid = win::wide(guid);
    let mut needed = 0u32;
    // SAFETY: a length query with no buffer.
    let _ = unsafe { GetVolumePathNamesForVolumeNameW(win::pcwstr(&wide_guid), None, &mut needed) };
    if needed == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u16; needed as usize];
    // SAFETY: the buffer is passed as a slice with its length.
    if unsafe {
        GetVolumePathNamesForVolumeNameW(win::pcwstr(&wide_guid), Some(&mut buffer), &mut needed)
    }
    .is_err()
    {
        return Vec::new();
    }
    let mut paths: Vec<String> = buffer
        .split(|&c| c == 0)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let path = String::from_utf16_lossy(part);
            if path.len() > 3 {
                path.trim_end_matches('\\').to_string()
            } else {
                path
            }
        })
        .collect();
    paths.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    paths
}

struct VolumeInformation {
    label: Option<String>,
    serial: u32,
    flags: u32,
    fs_type: String,
}

fn volume_information(root: &str) -> Option<VolumeInformation> {
    let wide_root = win::wide(root);
    let mut label = [0u16; 261];
    let mut fs_name = [0u16; 261];
    let (mut serial, mut flags) = (0u32, 0u32);
    // SAFETY: buffers are passed as slices; the scalars are out parameters.
    unsafe {
        GetVolumeInformationW(
            win::pcwstr(&wide_root),
            Some(&mut label),
            Some(&mut serial),
            None,
            Some(&mut flags),
            Some(&mut fs_name),
        )
    }
    .ok()?;
    let label = win::from_wide(&label);
    Some(VolumeInformation {
        label: (!label.is_empty()).then_some(label),
        serial,
        flags,
        fs_type: win::from_wide(&fs_name),
    })
}

fn space_of(root: &str, with_information: bool) -> Result<ProbeResult, String> {
    let wide_root = win::wide(root);
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated path and three out parameters.
    unsafe {
        GetDiskFreeSpaceExW(
            win::pcwstr(&wide_root),
            Some(&mut available),
            Some(&mut total),
            Some(&mut free),
        )
    }
    .map_err(|_| "The drive did not report its free space.".to_string())?;
    let information = if with_information {
        volume_information(root)
    } else {
        None
    };
    Ok(ProbeResult {
        space: Space {
            total,
            free,
            available,
        },
        fs_type: information.as_ref().map(|i| i.fs_type.clone()),
        label: None,
    })
}

fn remote_name(letter: char) -> Option<String> {
    let local = win::wide(&format!("{letter}:"));
    let mut buffer = vec![0u16; 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer and its length are passed together.
    let status = unsafe {
        WNetGetConnectionW(
            win::pcwstr(&local),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
    };
    status
        .is_ok()
        .then(|| win::from_wide(&buffer))
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_volume_is_listed_first() {
        let list = Volumes::new().list(Duration::from_secs(2));
        let system = list.volumes.first().expect("at least one volume");
        assert!(system.is_system, "{list:?}");
        assert_eq!(system.state, VolumeState::Ready);
        assert!(system.total_bytes > 0 && system.total_bytes >= system.free_bytes);
        assert_eq!(system.scan_roots(), [system.mount_paths[0].clone()]);
        assert!(!system.fs_type.is_empty());
    }
}
