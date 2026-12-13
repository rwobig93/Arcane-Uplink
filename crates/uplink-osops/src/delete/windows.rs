//! Windows delete backend: children are opened relative to their parent
//! handle with `FILE_OPEN_REPARSE_POINT`, so a junction or symlink is removed
//! as the link and its target is never touched.

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Storage::FileSystem::{
    FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx, GetFileInformationByHandleEx,
    SetFileInformationByHandle, DELETE, FILE_ACCESS_RIGHTS, FILE_BASIC_INFO,
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_DISPOSITION_INFO_EX_FLAGS, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES,
};

use super::{Backend, DirRemoveError, OpFailure, Opened};
use crate::error::ErrorCode;
use crate::path::SafeRoot;
use crate::win::{
    self, FileId, OpenSpec, OwnedHandle, ATTR_DIRECTORY, ATTR_READONLY, ATTR_REPARSE_POINT,
};

const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

pub(crate) struct WinDir {
    handle: OwnedHandle,
    listing: OwnedHandle,
}

pub(crate) struct WinBackend<'r> {
    root: &'r SafeRoot,
}

impl<'r> WinBackend<'r> {
    pub(crate) fn new(root: &'r SafeRoot) -> Self {
        Self { root }
    }
}

/// Opens one entry for deletion and classifies it from the open handle, not
/// from the listing, so a swap between listing and opening is seen.
pub(crate) fn open_entry(
    parent: &OwnedHandle,
    name: &[u16],
    expected: Option<FileId>,
) -> Result<Opened<WinDir, OwnedHandle>, OpFailure> {
    let open = |access: FILE_ACCESS_RIGHTS| {
        win::nt_open(
            Some(parent.raw()),
            name,
            OpenSpec {
                access,
                directory: false,
            },
        )
    };
    // Write-attributes lets a read-only flag be cleared on file systems
    // without POSIX delete; delete access alone is enough elsewhere.
    let handle = match open(DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES) {
        Err(win::ERROR_ACCESS_DENIED) => open(DELETE | FILE_READ_ATTRIBUTES),
        other => other,
    };
    let handle = match handle {
        Ok(handle) => handle,
        Err(code) => {
            return match win::code_of(code) {
                ErrorCode::NotFound => Ok(Opened::Gone),
                other => Err(OpFailure::of(other)),
            };
        }
    };
    if let Some(expected) = expected {
        if win::file_id(&handle).ok() != Some(expected) {
            return Err(OpFailure::of(ErrorCode::TargetChanged));
        }
    }
    let (attributes, tag) =
        win::attribute_tag(&handle).map_err(|code| OpFailure::of(win::code_of(code)))?;
    if attributes & ATTR_REPARSE_POINT != 0 && win::is_name_surrogate(tag) {
        return Ok(Opened::Leaf(handle, 0));
    }
    if attributes & ATTR_DIRECTORY != 0 {
        let listing =
            win::open_for_listing(&handle).map_err(|code| OpFailure::of(win::code_of(code)))?;
        return Ok(Opened::Dir(WinDir { handle, listing }));
    }
    let bytes = win::allocation_size(&handle);
    Ok(Opened::Leaf(handle, bytes))
}

/// Marks an open handle for deletion: POSIX semantics (the name goes away
/// at once) and ignoring the read-only flag, falling back to clearing the
/// flag and the classic disposition on file systems that refuse the
/// extended form (FAT, older SMB servers).
pub(crate) fn dispose(handle: &OwnedHandle) -> Result<(), u32> {
    let extended = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
        ),
    };
    // SAFETY: the struct and its size are passed together.
    let result = unsafe {
        SetFileInformationByHandle(
            handle.raw(),
            FileDispositionInfoEx,
            (&extended as *const FILE_DISPOSITION_INFO_EX).cast::<c_void>(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    let code = match result {
        Ok(()) => return Ok(()),
        Err(error) => win::win32_of(&error),
    };
    if !matches!(
        code,
        win::ERROR_INVALID_PARAMETER | win::ERROR_NOT_SUPPORTED | win::ERROR_INVALID_FUNCTION
    ) {
        return Err(code);
    }
    clear_read_only(handle);
    let classic = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the struct and its size are passed together.
    unsafe {
        SetFileInformationByHandle(
            handle.raw(),
            FileDispositionInfo,
            (&classic as *const FILE_DISPOSITION_INFO).cast::<c_void>(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|error| win::win32_of(&error))
}

fn clear_read_only(handle: &OwnedHandle) {
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: the struct and its size are passed together.
    let read = unsafe {
        GetFileInformationByHandleEx(
            handle.raw(),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast::<c_void>(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if read.is_err() || basic.FileAttributes & ATTR_READONLY == 0 {
        return;
    }
    let attributes = basic.FileAttributes & !ATTR_READONLY;
    // Zero times leave them unchanged; zero attributes would too, so a file
    // whose only attribute was read-only becomes "normal".
    let update = FILE_BASIC_INFO {
        FileAttributes: if attributes == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            attributes
        },
        ..FILE_BASIC_INFO::default()
    };
    // SAFETY: the struct and its size are passed together.
    let _ = unsafe {
        SetFileInformationByHandle(
            handle.raw(),
            FileBasicInfo,
            (&update as *const FILE_BASIC_INFO).cast::<c_void>(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
}

/// A disposition refused with access denied after the handle was opened
/// with delete access means the file is pinned, usually as a running image.
fn disposition_failure(code: u32) -> OpFailure {
    match code {
        win::ERROR_ACCESS_DENIED | win::ERROR_SHARING_VIOLATION => OpFailure::of(ErrorCode::InUse),
        other => match win::code_of(other) {
            ErrorCode::NotFound => OpFailure::of(ErrorCode::NotFound),
            code => OpFailure::of(code),
        },
    }
}

impl Backend for WinBackend<'_> {
    type Dir = WinDir;
    type Leaf = OwnedHandle;
    type Name = Vec<u16>;

    fn open_root(&mut self) -> Result<Opened<WinDir, OwnedHandle>, OpFailure> {
        open_entry(&self.root.parent, &self.root.name, Some(self.root.id))
    }

    fn list(&mut self, dir: &WinDir) -> Result<Vec<Vec<u16>>, OpFailure> {
        let entries =
            win::read_dir(&dir.listing).map_err(|code| OpFailure::of(win::code_of(code)))?;
        Ok(entries.into_iter().map(|entry| entry.name).collect())
    }

    fn open_child(
        &mut self,
        dir: &WinDir,
        name: &Vec<u16>,
    ) -> Result<Opened<WinDir, OwnedHandle>, OpFailure> {
        open_entry(&dir.listing, name, None)
    }

    fn remove_leaf(
        &mut self,
        _parent: Option<&WinDir>,
        leaf: &OwnedHandle,
    ) -> Result<(), OpFailure> {
        dispose(leaf).map_err(disposition_failure)
    }

    fn remove_dir(&mut self, _parent: Option<&WinDir>, dir: &WinDir) -> Result<(), DirRemoveError> {
        dispose(&dir.handle).map_err(|code| match code {
            win::ERROR_DIR_NOT_EMPTY => DirRemoveError::NotEmpty,
            other => DirRemoveError::Failed(disposition_failure(other)),
        })
    }

    fn child_path(&self, dir_path: &str, name: &Vec<u16>) -> String {
        format!("{dir_path}\\{}", String::from_utf16_lossy(name))
    }
}
