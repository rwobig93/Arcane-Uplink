//! Windows directory enumeration for the walker: one handle per folder and
//! batched `GetFileInformationByHandleEx` listings that carry sizes and
//! file ids without opening any file.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LookupPrivilegeValueW, TokenElevation,
    LUID_AND_ATTRIBUTES, SE_BACKUP_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileIdBothDirectoryInfo,
    FileIdBothDirectoryRestartInfo, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_ID_BOTH_DIR_INFO, FILE_ID_EXTD_DIR_INFO,
    FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, SYNCHRONIZE,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
    FSCTL_GET_REPARSE_POINT, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, SetThreadPriority,
    THREAD_MODE_BACKGROUND_BEGIN,
};
use windows::Win32::System::IO::DeviceIoControl;

use super::model::FileFlags;
use super::reparse::{self, IO_REPARSE_TAG_MOUNT_POINT};
use super::walker::{DirEnumerator, ListError, RawEntry, RawKind, RawListing, RootFacts};
use crate::win::{self, OwnedHandle};

const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_SPARSE: u32 = 0x200;
const ATTR_COMPRESSED: u32 = 0x800;
pub(crate) const ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub(crate) const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Directory information classes, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfoClass {
    IdExtd,
    IdBoth,
    Full,
}

impl InfoClass {
    fn classes(self) -> (FILE_INFO_BY_HANDLE_CLASS, FILE_INFO_BY_HANDLE_CLASS) {
        match self {
            Self::IdExtd => (FileIdExtdDirectoryRestartInfo, FileIdExtdDirectoryInfo),
            Self::IdBoth => (FileIdBothDirectoryRestartInfo, FileIdBothDirectoryInfo),
            Self::Full => (FileFullDirectoryRestartInfo, FileFullDirectoryInfo),
        }
    }

    fn next(self) -> Option<Self> {
        match self {
            Self::IdExtd => Some(Self::IdBoth),
            Self::IdBoth => Some(Self::Full),
            Self::Full => None,
        }
    }
}

pub struct WindowsEnumerator {
    elevated: bool,
}

impl WindowsEnumerator {
    /// Checks elevation once; an elevated token that holds
    /// `SeBackupPrivilege` has it enabled for the process so backup
    /// semantics read past folder ACLs.
    pub fn new() -> Self {
        let elevated = is_elevated();
        if elevated {
            BACKUP_ENABLED.get_or_init(enable_backup_privilege);
        }
        Self { elevated }
    }
}

impl Default for WindowsEnumerator {
    fn default() -> Self {
        Self::new()
    }
}

static PROCESS_ELEVATED: OnceLock<bool> = OnceLock::new();
static BACKUP_ENABLED: OnceLock<bool> = OnceLock::new();

/// `\\?\` form of an absolute path so long paths work.
fn long_path(path: &Path) -> Vec<u16> {
    let text: Vec<u16> = path.as_os_str().encode_wide().collect();
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let unc: Vec<u16> = r"\\".encode_utf16().collect();
    let mut out = Vec::with_capacity(text.len() + 8);
    if text.starts_with(&prefix) || !path.is_absolute() {
        out.extend_from_slice(&text);
    } else if text.starts_with(&unc) {
        out.extend(r"\\?\UNC\".encode_utf16());
        out.extend_from_slice(&text[2..]);
    } else {
        out.extend_from_slice(&prefix);
        out.extend_from_slice(&text);
    }
    out.push(0);
    out
}

fn open_dir(path: &Path, access: u32) -> Result<OwnedHandle, ListError> {
    let wide = long_path(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    };
    handle
        .map(OwnedHandle::new)
        .map_err(|error| list_error(win::win32_of(&error)))
}

fn list_error(code: u32) -> ListError {
    match code {
        win::ERROR_ACCESS_DENIED => ListError::Denied,
        win::ERROR_FILE_NOT_FOUND | win::ERROR_PATH_NOT_FOUND | win::ERROR_DELETE_PENDING => {
            ListError::NotFound
        }
        code => ListError::Other(std::io::Error::from_raw_os_error(code as i32).to_string()),
    }
}

fn file_system_name(handle: &OwnedHandle) -> Option<String> {
    let mut name = [0u16; 64];
    // SAFETY: the buffer is passed with its length.
    unsafe { GetVolumeInformationByHandleW(handle.raw(), None, None, None, None, Some(&mut name)) }
        .ok()?;
    Some(win::from_wide(&name))
}

/// Reads a mount point's target to tell a volume mount from a junction.
fn is_volume_mount(path: &Path) -> bool {
    let Ok(handle) = open_dir(path, FILE_READ_ATTRIBUTES.0) else {
        return false;
    };
    let mut buffer = vec![0u8; 16 * 1024];
    let mut returned = 0u32;
    // SAFETY: the out buffer is passed with its length.
    let ok = unsafe {
        DeviceIoControl(
            handle.raw(),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    ok.is_ok() && reparse::mount_target_is_volume(&buffer[..returned as usize])
}

impl DirEnumerator for WindowsEnumerator {
    fn open_root(&self, root: &Path) -> Result<RootFacts, ListError> {
        let handle = open_dir(root, FILE_LIST_DIRECTORY.0 | SYNCHRONIZE.0)?;
        let dedupe_ids = file_system_name(&handle).is_some_and(|name| {
            name.eq_ignore_ascii_case("NTFS") || name.eq_ignore_ascii_case("ReFS")
        });
        Ok(RootFacts {
            device: None,
            dedupe_ids,
        })
    }

    fn list(&self, dir: &Path, cancel: &AtomicBool, out: &mut RawListing) -> Result<(), ListError> {
        let handle = open_dir(dir, FILE_LIST_DIRECTORY.0 | SYNCHRONIZE.0)?;
        // 64 KiB, 8-byte aligned.
        let mut buffer = vec![0u64; 8 * 1024];
        let mut class = InfoClass::IdExtd;
        let mut first = true;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(ListError::Cancelled);
            }
            let (restart, next) = class.classes();
            // SAFETY: the buffer and its byte length are passed together.
            let result = unsafe {
                GetFileInformationByHandleEx(
                    handle.raw(),
                    if first { restart } else { next },
                    buffer.as_mut_ptr().cast::<c_void>(),
                    (buffer.len() * 8) as u32,
                )
            };
            if let Err(error) = result {
                let code = win::win32_of(&error);
                if code == win::ERROR_NO_MORE_FILES {
                    return Ok(());
                }
                let unsupported = matches!(
                    code,
                    win::ERROR_INVALID_PARAMETER
                        | win::ERROR_INVALID_FUNCTION
                        | win::ERROR_NOT_SUPPORTED
                );
                if first && unsupported {
                    if let Some(fallback) = class.next() {
                        class = fallback;
                        continue;
                    }
                }
                return Err(list_error(code));
            }
            first = false;
            // SAFETY: the buffer is plain memory of the stated length.
            let bytes = unsafe {
                std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8)
            };
            parse_batch(class, bytes, dir, out);
        }
    }

    fn elevated(&self) -> bool {
        self.elevated
    }

    fn suggested_threads(&self, root: &Path) -> usize {
        let parallel = std::thread::available_parallelism().map_or(4, |n| n.get());
        match seek_penalty(root) {
            Some(true) => 2,
            Some(false) => parallel.min(8),
            None => 4,
        }
    }
}

struct Layout {
    attributes: usize,
    name_len: usize,
    ea: usize,
    end_of_file: usize,
    allocation: usize,
    id: Option<(usize, usize)>,
    name: usize,
}

impl InfoClass {
    fn layout(self) -> Layout {
        match self {
            Self::IdExtd => Layout {
                attributes: offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes),
                name_len: offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength),
                ea: offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag),
                end_of_file: offset_of!(FILE_ID_EXTD_DIR_INFO, EndOfFile),
                allocation: offset_of!(FILE_ID_EXTD_DIR_INFO, AllocationSize),
                id: Some((offset_of!(FILE_ID_EXTD_DIR_INFO, FileId), 16)),
                name: offset_of!(FILE_ID_EXTD_DIR_INFO, FileName),
            },
            Self::IdBoth => Layout {
                attributes: offset_of!(FILE_ID_BOTH_DIR_INFO, FileAttributes),
                name_len: offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength),
                // EaSize holds the reparse tag for reparse points.
                ea: offset_of!(FILE_ID_BOTH_DIR_INFO, EaSize),
                end_of_file: offset_of!(FILE_ID_BOTH_DIR_INFO, EndOfFile),
                allocation: offset_of!(FILE_ID_BOTH_DIR_INFO, AllocationSize),
                id: Some((offset_of!(FILE_ID_BOTH_DIR_INFO, FileId), 8)),
                name: offset_of!(FILE_ID_BOTH_DIR_INFO, FileName),
            },
            Self::Full => Layout {
                attributes: offset_of!(FILE_FULL_DIR_INFO, FileAttributes),
                name_len: offset_of!(FILE_FULL_DIR_INFO, FileNameLength),
                ea: offset_of!(FILE_FULL_DIR_INFO, EaSize),
                end_of_file: offset_of!(FILE_FULL_DIR_INFO, EndOfFile),
                allocation: offset_of!(FILE_FULL_DIR_INFO, AllocationSize),
                id: None,
                name: offset_of!(FILE_FULL_DIR_INFO, FileName),
            },
        }
    }
}

fn is_bad_clus_name(name: &[u16]) -> bool {
    name.len() == "$BadClus".len()
        && name
            .iter()
            .zip("$BadClus".bytes())
            .all(|(unit, byte)| *unit == u16::from(byte))
}

fn parse_batch(class: InfoClass, bytes: &[u8], dir: &Path, out: &mut RawListing) {
    let layout = class.layout();
    let at_volume_root = dir.parent().is_none();
    let u32_at = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let u64_at = |at: usize| {
        bytes
            .get(at..at + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
    };
    let mut offset = 0usize;
    let mut name = Vec::with_capacity(260);
    loop {
        let (Some(next), Some(attributes), Some(name_len), Some(ea)) = (
            u32_at(offset),
            u32_at(offset + layout.attributes),
            u32_at(offset + layout.name_len),
            u32_at(offset + layout.ea),
        ) else {
            return;
        };
        let start = offset + layout.name;
        let Some(raw) = bytes.get(start..start + name_len as usize) else {
            return;
        };
        name.clear();
        name.extend(
            raw.chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]])),
        );
        let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
        // `$BadClus` is NTFS bookkeeping whose stream spans the whole volume.
        let is_bad_clus = at_volume_root && is_bad_clus_name(&name);
        if !is_dot && !is_bad_clus {
            let logical = u64_at(offset + layout.end_of_file).unwrap_or(0);
            let alloc = u64_at(offset + layout.allocation).unwrap_or(0);
            let identity = layout.id.and_then(|(at, len)| {
                let raw = bytes.get(offset + at..offset + at + len)?;
                let mut wide = [0u8; 16];
                wide[..len].copy_from_slice(raw);
                Some(u128::from_le_bytes(wide))
            });
            out.push(
                &name,
                classify(attributes, ea, logical, alloc, identity, dir, &name),
            );
        }
        if next == 0 {
            return;
        }
        offset += next as usize;
    }
}

fn classify(
    attributes: u32,
    ea_or_tag: u32,
    logical: u64,
    alloc: u64,
    identity: Option<u128>,
    dir: &Path,
    name: &[u16],
) -> RawEntry {
    let is_dir = attributes & win::ATTR_DIRECTORY != 0;
    let tag = if attributes & win::ATTR_REPARSE_POINT != 0 {
        ea_or_tag
    } else {
        0
    };
    let mut entry = if is_dir {
        RawEntry::dir()
    } else {
        RawEntry::file(alloc, logical)
    };
    if tag != 0 && win::is_name_surrogate(tag) {
        entry.kind = if is_dir {
            let mount = tag == IO_REPARSE_TAG_MOUNT_POINT
                && is_volume_mount(&dir.join(std::ffi::OsString::from_wide(name)));
            RawKind::DirLink { mount }
        } else {
            RawKind::FileLink
        };
        return entry;
    }
    if is_dir {
        entry.recall_on_open = attributes & ATTR_RECALL_ON_OPEN != 0;
        return entry;
    }
    let mut flags = FileFlags::empty();
    for (bit, flag) in [
        (ATTR_RECALL_ON_DATA_ACCESS, FileFlags::CLOUD),
        (ATTR_SPARSE, FileFlags::SPARSE),
        (ATTR_COMPRESSED, FileFlags::COMPRESSED),
        (ATTR_HIDDEN, FileFlags::HIDDEN),
        (ATTR_SYSTEM, FileFlags::SYSTEM),
    ] {
        if attributes & bit != 0 {
            flags.insert(flag);
        }
    }
    entry.flags = flags;
    entry.identity = identity.filter(|id| *id != 0);
    entry
}

fn process_is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: out parameter for the token handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let token = OwnedHandle::new(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: the out buffer is correctly sized.
    let ok = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

/// Whether the current process token is elevated.
pub(crate) fn is_elevated() -> bool {
    *PROCESS_ELEVATED.get_or_init(process_is_elevated)
}

fn enable_backup_privilege() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: out parameter for the token handle.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    }
    .is_err()
    {
        return false;
    }
    let token = OwnedHandle::new(token);
    let mut luid = LUID::default();
    // SAFETY: out parameter for the privilege id.
    if unsafe { LookupPrivilegeValueW(PCWSTR::null(), SE_BACKUP_NAME, &mut luid) }.is_err() {
        return false;
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: `privileges` is a valid single-entry list.
    let adjusted =
        unsafe { AdjustTokenPrivileges(token.raw(), false, Some(&privileges), 0, None, None) };
    // ERROR_NOT_ALL_ASSIGNED (1300) means the token does not hold it.
    // SAFETY: reads the calling thread's last error.
    adjusted.is_ok() && unsafe { GetLastError() }.0 != 1300
}

/// Lowers the calling thread's CPU and I/O priority.
pub(crate) fn lower_thread_priority() {
    // SAFETY: affects only the calling thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
}

/// Whether the drive under `root` is rotational, from its seek penalty.
fn seek_penalty(root: &Path) -> Option<bool> {
    let text = root.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let bytes = text.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let device = win::wide(&format!(r"\\.\{}:", bytes[0] as char));
    // SAFETY: `device` is NUL-terminated; zero access only queries.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(device.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .ok()?;
    let handle = OwnedHandle::new(handle);
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut returned = 0u32;
    // SAFETY: in and out buffers are passed with their sizes.
    unsafe {
        DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast::<c_void>()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some((&mut answer as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast::<c_void>()),
            size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    Some(answer.IncursSeekPenalty)
}
