//! Shared Win32 and NT helpers: owned handles, handle-relative opens that
//! never follow reparse points, attribute and identity queries, and
//! directory enumeration through a handle.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{PCWSTR, PWSTR};
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_OPTIONS,
};
use windows::Win32::Foundation::{
    CloseHandle, RtlNtStatusToDosError, HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};
use windows::Win32::Storage::FileSystem::{
    FileAttributeTagInfo, FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileStandardInfo,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    BY_HANDLE_FILE_INFORMATION, FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    GETFINALPATHNAMEBYHANDLE_FLAGS, SYNCHRONIZE, VOLUME_NAME_DOS,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;

use crate::error::ErrorCode;

pub(crate) const ATTR_READONLY: u32 = 0x1;
pub(crate) const ATTR_DIRECTORY: u32 = 0x10;
pub(crate) const ATTR_REPARSE_POINT: u32 = 0x400;

pub(crate) const ERROR_FILE_NOT_FOUND: u32 = 2;
pub(crate) const ERROR_PATH_NOT_FOUND: u32 = 3;
pub(crate) const ERROR_ACCESS_DENIED: u32 = 5;
pub(crate) const ERROR_INVALID_FUNCTION: u32 = 1;
pub(crate) const ERROR_NO_MORE_FILES: u32 = 18;
pub(crate) const ERROR_SHARING_VIOLATION: u32 = 32;
pub(crate) const ERROR_LOCK_VIOLATION: u32 = 33;
pub(crate) const ERROR_NOT_SUPPORTED: u32 = 50;
pub(crate) const ERROR_INVALID_PARAMETER: u32 = 87;
pub(crate) const ERROR_DIR_NOT_EMPTY: u32 = 145;
pub(crate) const ERROR_DIRECTORY: u32 = 267;
pub(crate) const ERROR_DELETE_PENDING: u32 = 303;
pub(crate) const ERROR_MORE_DATA: u32 = 234;

/// `STATUS_CANNOT_DELETE`: the file is mapped as an image or otherwise pinned.
const STATUS_CANNOT_DELETE: i32 = 0xC000_0121_u32 as i32;

/// `IsReparseTagNameSurrogate`: symlinks, junctions and mount points name
/// another file; cloud, dedup and WOF tags do not.
pub(crate) fn is_name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// Classifies a Win32 error code.
pub(crate) fn code_of(error: u32) -> ErrorCode {
    match error {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DELETE_PENDING => ErrorCode::NotFound,
        ERROR_ACCESS_DENIED => ErrorCode::AccessDenied,
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => ErrorCode::InUse,
        ERROR_DIRECTORY => ErrorCode::TargetChanged,
        _ => ErrorCode::Internal,
    }
}

/// The Win32 code inside a `windows` crate error.
pub(crate) fn win32_of(error: &windows::core::Error) -> u32 {
    let hresult = error.code().0 as u32;
    if hresult & 0xFFFF_0000 == 0x8007_0000 {
        hresult & 0xFFFF
    } else {
        hresult
    }
}

pub(crate) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// Takes ownership of a handle returned by a Win32 call.
    pub(crate) fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle is owned and closed exactly once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// Kernel handles may be used from any thread.
unsafe impl Send for OwnedHandle {}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

pub(crate) fn pcwstr(buffer: &[u16]) -> PCWSTR {
    PCWSTR(buffer.as_ptr())
}

/// Access and options for [`nt_open`].
pub(crate) struct OpenSpec {
    pub access: FILE_ACCESS_RIGHTS,
    pub directory: bool,
}

/// Opens `name` relative to `root` (or an absolute NT path when `root` is
/// `None`) without following a reparse point in the final component. An
/// empty `name` reopens `root` itself. Returns the Win32 error on failure.
pub(crate) fn nt_open(
    root: Option<HANDLE>,
    name: &[u16],
    spec: OpenSpec,
) -> Result<OwnedHandle, u32> {
    let bytes = u16::try_from(name.len() * 2).map_err(|_| ERROR_INVALID_PARAMETER)?;
    let object_name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: PWSTR(name.as_ptr().cast_mut()),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.unwrap_or_default(),
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut options: NTCREATEFILE_CREATE_OPTIONS =
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT;
    if spec.directory {
        options |= FILE_DIRECTORY_FILE;
    }
    let mut handle = HANDLE::default();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer refers to a live local for the duration of the call.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            spec.access | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            None,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            options,
            None,
            0,
        )
    };
    if status.is_ok() {
        Ok(OwnedHandle::new(handle))
    } else {
        Err(nt_to_win32(status))
    }
}

pub(crate) fn nt_to_win32(status: NTSTATUS) -> u32 {
    if status.0 == STATUS_CANNOT_DELETE {
        return ERROR_SHARING_VIOLATION;
    }
    // SAFETY: a pure lookup.
    unsafe { RtlNtStatusToDosError(status) }
}

/// The NT path of a drive root, such as `\??\C:\`.
pub(crate) fn nt_drive_root(drive: char) -> Vec<u16> {
    format!("\\??\\{drive}:\\").encode_utf16().collect()
}

/// `(attributes, reparse tag)` of an open handle.
pub(crate) fn attribute_tag(handle: &OwnedHandle) -> Result<(u32, u32), u32> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `info` is a correctly sized out buffer.
    unsafe {
        GetFileInformationByHandleEx(
            handle.raw(),
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast::<c_void>(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }
    .map_err(|e| win32_of(&e))?;
    Ok((info.FileAttributes, info.ReparseTag))
}

/// Volume serial and file index: the identity of an open file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    pub volume: u32,
    pub index: u64,
}

pub(crate) fn file_id(handle: &OwnedHandle) -> Result<FileId, u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `info` is a correctly sized out buffer.
    unsafe { GetFileInformationByHandle(handle.raw(), &mut info) }.map_err(|e| win32_of(&e))?;
    Ok(FileId {
        volume: info.dwVolumeSerialNumber,
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

/// Allocated size on disk.
pub(crate) fn allocation_size(handle: &OwnedHandle) -> u64 {
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: `info` is a correctly sized out buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.raw(),
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast::<c_void>(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if ok.is_ok() {
        u64::try_from(info.AllocationSize).unwrap_or(0)
    } else {
        0
    }
}

/// The normalised DOS path of an open handle, without the `\\?\` prefix.
pub(crate) fn final_path(handle: &OwnedHandle) -> Result<String, u32> {
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: the buffer length is passed with the buffer.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                handle.raw(),
                &mut buffer,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32);
        }
        if len < buffer.len() {
            let path = String::from_utf16_lossy(&buffer[..len]);
            return Ok(match path.strip_prefix("\\\\?\\UNC\\") {
                Some(rest) => format!("\\\\{rest}"),
                None => path
                    .strip_prefix("\\\\?\\")
                    .map(str::to_string)
                    .unwrap_or(path),
            });
        }
        buffer.resize(len + 1, 0);
    }
}

/// One entry of a directory listing.
#[derive(Debug, Clone)]
pub(crate) struct DirEntry {
    pub name: Vec<u16>,
    pub attributes: u32,
    /// Valid when `attributes` has the reparse point bit.
    pub reparse_tag: u32,
}

impl DirEntry {
    pub(crate) fn is_dot(&self) -> bool {
        self.name == [b'.' as u16] || self.name == [b'.' as u16, b'.' as u16]
    }

    pub(crate) fn is_directory(&self) -> bool {
        self.attributes & ATTR_DIRECTORY != 0
    }

    pub(crate) fn is_name_surrogate(&self) -> bool {
        self.attributes & ATTR_REPARSE_POINT != 0 && is_name_surrogate(self.reparse_tag)
    }
}

/// Reopens a directory handle for listing.
pub(crate) fn open_for_listing(dir: &OwnedHandle) -> Result<OwnedHandle, u32> {
    nt_open(
        Some(dir.raw()),
        &[],
        OpenSpec {
            access: FILE_LIST_DIRECTORY,
            directory: true,
        },
    )
}

/// Lists every entry of a directory opened with `FILE_LIST_DIRECTORY`,
/// without `.` and `..`.
pub(crate) fn read_dir(handle: &OwnedHandle) -> Result<Vec<DirEntry>, u32> {
    // 64 KiB, 8-byte aligned.
    let mut buffer = vec![0u64; 8 * 1024];
    let mut entries = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        // SAFETY: the buffer and its byte length are passed together.
        let result = unsafe {
            GetFileInformationByHandleEx(
                handle.raw(),
                class,
                buffer.as_mut_ptr().cast::<c_void>(),
                (buffer.len() * 8) as u32,
            )
        };
        if let Err(error) = result {
            let code = win32_of(&error);
            if code == ERROR_NO_MORE_FILES {
                return Ok(entries);
            }
            return Err(code);
        }
        class = FileFullDirectoryInfo;
        // SAFETY: the buffer is plain memory of the stated length.
        let bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8) };
        parse_full_dir_info(bytes, &mut entries);
    }
}

fn parse_full_dir_info(bytes: &[u8], entries: &mut Vec<DirEntry>) {
    let name_offset = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
    let read_u32 = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let mut offset = 0usize;
    loop {
        let (Some(next), Some(attributes), Some(name_len), Some(ea_size)) = (
            read_u32(offset),
            read_u32(offset + std::mem::offset_of!(FILE_FULL_DIR_INFO, FileAttributes)),
            read_u32(offset + std::mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength)),
            read_u32(offset + std::mem::offset_of!(FILE_FULL_DIR_INFO, EaSize)),
        ) else {
            return;
        };
        let start = offset + name_offset;
        let Some(raw) = bytes.get(start..start + name_len as usize) else {
            return;
        };
        let name: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let entry = DirEntry {
            name,
            attributes,
            // FILE_FULL_DIR_INFO reuses EaSize for the reparse tag.
            reparse_tag: if attributes & ATTR_REPARSE_POINT != 0 {
                ea_size
            } else {
                0
            },
        };
        if !entry.is_dot() {
            entries.push(entry);
        }
        if next == 0 {
            return;
        }
        offset += next as usize;
    }
}
