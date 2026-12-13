//! Windows: walk from the volume root with handle-relative opens that never
//! follow a symlink, junction or mount point, then confirm the final path.

use windows::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_READ_ATTRIBUTES, FILE_TRAVERSE};

use super::{EntryKind, LocalPath, PathError};
use crate::win::{self, FileId, OpenSpec, OwnedHandle, ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use uplink_core::entity_policy::{NormalPath, OsFlavor};

const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOTE: u32 = 4;

/// A verified target: an open handle to its parent folder plus its name, so
/// later operations work relative to a folder that was reached without
/// following any link.
pub struct SafeRoot {
    pub(crate) parent: OwnedHandle,
    pub(crate) name: Vec<u16>,
    pub(crate) id: FileId,
    path: LocalPath,
    kind: EntryKind,
}

impl SafeRoot {
    pub fn open(path: &LocalPath) -> Result<Self, PathError> {
        let normal = path.normal();
        let Some(drive) = normal.drive() else {
            return Err(PathError::Invalid(
                uplink_core::entity_policy::PathRefusal::NotAbsolute,
            ));
        };
        let segments = normal.segments();
        let Some((last, ancestors)) = segments.split_last() else {
            return Err(PathError::Root);
        };

        let root = win::wide(&format!("{drive}:\\"));
        // SAFETY: a NUL-terminated string.
        match unsafe { GetDriveTypeW(win::pcwstr(&root)) } {
            DRIVE_REMOTE => return Err(PathError::Network),
            DRIVE_NO_ROOT_DIR => return Err(PathError::NotFound),
            _ => {}
        }

        let walk = OpenSpec {
            access: FILE_TRAVERSE | FILE_READ_ATTRIBUTES,
            directory: false,
        };
        let mut parent = win::nt_open(
            None,
            &win::nt_drive_root(drive),
            OpenSpec {
                directory: true,
                ..walk
            },
        )
        .map_err(open_error)?;
        let mut reached = NormalPath::parse(&format!("{drive}:\\"), OsFlavor::Windows)
            .map_err(PathError::Invalid)?;
        for segment in ancestors {
            reached = reached.join(segment);
            let name: Vec<u16> = segment.encode_utf16().collect();
            let next = win::nt_open(
                Some(parent.raw()),
                &name,
                OpenSpec {
                    access: walk.access,
                    directory: false,
                },
            )
            .map_err(open_error)?;
            let (attributes, tag) = win::attribute_tag(&next).map_err(open_error)?;
            if attributes & ATTR_REPARSE_POINT != 0 && win::is_name_surrogate(tag) {
                return Err(PathError::LinkInPath {
                    at: reached.display(),
                });
            }
            if attributes & ATTR_DIRECTORY == 0 {
                return Err(PathError::NotADirectory {
                    at: reached.display(),
                });
            }
            parent = next;
        }

        let name: Vec<u16> = last.encode_utf16().collect();
        let target = win::nt_open(
            Some(parent.raw()),
            &name,
            OpenSpec {
                access: FILE_READ_ATTRIBUTES,
                directory: false,
            },
        )
        .map_err(open_error)?;
        let (attributes, tag) = win::attribute_tag(&target).map_err(open_error)?;
        let kind = if attributes & ATTR_REPARSE_POINT != 0 && win::is_name_surrogate(tag) {
            EntryKind::Link
        } else if attributes & ATTR_DIRECTORY != 0 {
            EntryKind::Directory
        } else {
            EntryKind::File
        };

        // Catches short names, SUBST drives and anything else that names the
        // target differently from the requested path.
        let actual = win::final_path(&target).map_err(open_error)?;
        let same = NormalPath::parse(&actual, OsFlavor::Windows)
            .is_ok_and(|resolved| resolved.same_as(normal));
        if !same {
            return Err(PathError::TargetChanged { actual });
        }
        let id = win::file_id(&target).map_err(open_error)?;

        Ok(Self {
            parent,
            name,
            id,
            path: path.clone(),
            kind,
        })
    }

    pub fn path(&self) -> &LocalPath {
        &self.path
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }
}

fn open_error(code: u32) -> PathError {
    match code {
        win::ERROR_FILE_NOT_FOUND | win::ERROR_PATH_NOT_FOUND | win::ERROR_DELETE_PENDING => {
            PathError::NotFound
        }
        win::ERROR_ACCESS_DENIED => PathError::AccessDenied,
        other => PathError::Os {
            code: i64::from(other),
        },
    }
}
