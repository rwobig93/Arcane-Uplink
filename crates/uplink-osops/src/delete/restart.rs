//! Removal at the next restart for items a running program keeps open
//! (Windows only; Linux removes open files at once).

use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, FailureList};
use crate::path::{PathError, SafeRoot};

/// Windows stores each entry in one registry value that every boot
/// processes, so the list is kept short.
pub const MAX_RESTART_ENTRIES: usize = 10_000;

/// Paths longer than this need the `\\?\` form.
const MAX_SHORT_PATH: usize = 259;

/// Why an item was not registered.
#[cfg(windows)]
const UNSAFE_AT_RESTART: &str = "This item is in a folder that standard users can change, so it cannot be removed safely at restart. Close the program that uses it and delete it again.";

/// Limits of removal at restart, shown to the user before they choose it.
pub const RESTART_NOTES: &[&str] = &[
    "The items stay, and keep using space, until the PC restarts.",
    "Windows removes them early in startup. Anything a program recreates before then stays.",
    "A folder is removed only if everything inside it is removed too.",
    "Links inside the folder are removed now, because the items they point to must not be touched at restart.",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartReport {
    /// Files and folders registered for removal at restart.
    pub scheduled: u64,
    /// Links removed immediately.
    pub links_removed: u64,
    pub failures: FailureList,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestartError {
    #[error("removal at restart is not available on this system")]
    Unsupported,
    #[error("more than {MAX_RESTART_ENTRIES} items")]
    TooMany,
    #[error("cancelled")]
    Cancelled,
    #[error(transparent)]
    Path(#[from] PathError),
}

impl RestartError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Unsupported => ErrorCode::Unsupported,
            Self::TooMany => ErrorCode::TooMany,
            Self::Cancelled => ErrorCode::Internal,
            Self::Path(error) => error.code(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unsupported => {
                "Linux can remove files that are in use. End the process that holds them instead.".to_string()
            }
            Self::TooMany => format!(
                "More than {MAX_RESTART_ENTRIES} items are still in use. Close the programs that use them and try again."
            ),
            Self::Cancelled => "Scheduling was cancelled.".to_string(),
            Self::Path(error) => error.message(),
        }
    }
}

/// The ordered `MoveFileEx` entries: every child before its folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartPlan {
    entries: Vec<String>,
}

impl RestartPlan {
    /// Adds the next path in post-order (children before their folder).
    pub fn push(&mut self, path: String) -> Result<(), RestartError> {
        if self.entries.len() >= MAX_RESTART_ENTRIES {
            return Err(RestartError::TooMany);
        }
        self.entries.push(path);
        Ok(())
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// The NUL-terminated UTF-16 argument for `MoveFileExW`.
    pub fn argument(path: &str) -> Vec<u16> {
        let text = if path.encode_utf16().count() > MAX_SHORT_PATH {
            format!("\\\\?\\{path}")
        } else {
            path.to_string()
        };
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

/// Registers the target and everything inside it for removal at the next
/// restart. Needs administrator rights. Blocking.
#[cfg(not(windows))]
pub fn schedule_at_restart(
    _root: &SafeRoot,
    _cancel: &AtomicBool,
) -> Result<RestartReport, RestartError> {
    Err(RestartError::Unsupported)
}

/// Registers the target and everything inside it for removal at the next
/// restart. Needs administrator rights. Items below a folder that
/// non-administrators can change are reported as failures instead. Blocking.
#[cfg(windows)]
pub fn schedule_at_restart(
    root: &SafeRoot,
    cancel: &AtomicBool,
) -> Result<RestartReport, RestartError> {
    use std::sync::atomic::Ordering;

    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, FILE_READ_ATTRIBUTES, MOVEFILE_DELAY_UNTIL_REBOOT,
    };

    use super::restart_guard::RestartGuard;
    use super::windows::{dispose, open_entry};
    use super::Opened;
    use crate::error::PathFailure;
    use crate::win::{self, DirEntry, OpenSpec, OwnedHandle, ATTR_DIRECTORY, ATTR_REPARSE_POINT};

    struct Frame {
        listing: OwnedHandle,
        path: String,
        entries: Vec<DirEntry>,
        next: usize,
    }

    let mut report = RestartReport::default();
    let mut plan = RestartPlan::default();
    let mut frames: Vec<Frame> = Vec::new();
    let root_path = root.path().as_str().to_string();

    let remove_link =
        |parent: &OwnedHandle, name: &[u16], path: &str, report: &mut RestartReport| {
            let outcome = match open_entry(parent, name, None) {
                Ok(Opened::Leaf(handle, _)) => dispose(&handle).map_err(win::code_of),
                Ok(_) => Ok(()),
                Err(failure) => Err(failure.code),
            };
            match outcome {
                Ok(()) => report.links_removed += 1,
                Err(code) => report.failures.push(PathFailure {
                    path: path.to_string(),
                    code,
                    message: "This link could not be removed.".to_string(),
                }),
            }
        };

    let open_dir = |parent: &OwnedHandle, name: &[u16]| -> Result<Option<OwnedHandle>, u32> {
        let handle = win::nt_open(
            Some(parent.raw()),
            name,
            OpenSpec {
                access: FILE_READ_ATTRIBUTES,
                directory: false,
            },
        )?;
        let (attributes, tag) = win::attribute_tag(&handle)?;
        if attributes & ATTR_REPARSE_POINT != 0 && win::is_name_surrogate(tag)
            || attributes & ATTR_DIRECTORY == 0
        {
            return Ok(None);
        }
        win::open_for_listing(&handle).map(Some)
    };

    let path_error = |code: u32| match win::code_of(code) {
        ErrorCode::NotFound => PathError::NotFound,
        ErrorCode::AccessDenied => PathError::AccessDenied,
        _ => PathError::Os {
            code: i64::from(code),
        },
    };
    let refusal = |path: &str| PathFailure {
        path: path.to_string(),
        code: ErrorCode::Unsupported,
        message: UNSAFE_AT_RESTART.to_string(),
    };
    let mut guard = RestartGuard::default();
    // Refused before the walk, so that no link inside is removed for nothing.
    if root.kind() != crate::path::EntryKind::Link && !guard.allows(&root_path) {
        report.failures.push(refusal(&root_path));
        return Ok(report);
    }
    match root.kind() {
        crate::path::EntryKind::Link => {
            remove_link(&root.parent, &root.name, &root_path, &mut report);
            return Ok(report);
        }
        crate::path::EntryKind::File => plan.push(root_path.clone())?,
        crate::path::EntryKind::Directory => {
            match open_dir(&root.parent, &root.name).map_err(path_error)? {
                Some(listing) => {
                    let entries = win::read_dir(&listing).map_err(path_error)?;
                    frames.push(Frame {
                        listing,
                        path: root_path.clone(),
                        entries,
                        next: 0,
                    });
                }
                None => {
                    return Err(RestartError::Path(PathError::TargetChanged {
                        actual: root_path,
                    }))
                }
            }
        }
    }

    while let Some(top) = frames.last_mut() {
        if cancel.load(Ordering::Relaxed) {
            return Err(RestartError::Cancelled);
        }
        if top.next < top.entries.len() {
            let entry = top.entries[top.next].clone();
            top.next += 1;
            let child = format!("{}\\{}", top.path, String::from_utf16_lossy(&entry.name));
            if entry.is_name_surrogate() {
                remove_link(&top.listing, &entry.name, &child, &mut report);
            } else if entry.is_directory() {
                match open_dir(&top.listing, &entry.name) {
                    Ok(Some(listing)) => match win::read_dir(&listing) {
                        Ok(entries) => frames.push(Frame {
                            listing,
                            path: child,
                            entries,
                            next: 0,
                        }),
                        Err(code) => report.failures.push(PathFailure {
                            path: child,
                            code: win::code_of(code),
                            message: "This folder could not be read.".to_string(),
                        }),
                    },
                    Ok(None) => plan.push(child)?,
                    Err(code) => report.failures.push(PathFailure {
                        path: child,
                        code: win::code_of(code),
                        message: "This folder could not be opened.".to_string(),
                    }),
                }
            } else {
                plan.push(child)?;
            }
            continue;
        }
        let frame = frames.pop().expect("a frame is on the stack");
        plan.push(frame.path)?;
    }

    for path in plan.entries() {
        if !guard.allows(path) {
            report.failures.push(refusal(path));
            continue;
        }
        let argument = RestartPlan::argument(path);
        // SAFETY: a NUL-terminated path; a null target means delete.
        let result = unsafe {
            MoveFileExW(
                win::pcwstr(&argument),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            )
        };
        match result {
            Ok(()) => report.scheduled += 1,
            Err(error) => {
                let code = win::code_of(win::win32_of(&error));
                let message = if code == ErrorCode::AccessDenied {
                    "Removing items at restart needs administrator rights."
                } else {
                    "This item could not be scheduled for removal at restart."
                };
                report.failures.push(PathFailure {
                    path: path.clone(),
                    code,
                    message: message.to_string(),
                });
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_caps_entries() {
        let mut plan = RestartPlan::default();
        for n in 0..MAX_RESTART_ENTRIES {
            plan.push(format!("C:\\x\\{n}")).unwrap();
        }
        assert_eq!(plan.push("C:\\x\\over".into()), Err(RestartError::TooMany));
        assert_eq!(plan.entries().len(), MAX_RESTART_ENTRIES);
    }

    #[test]
    fn arguments_are_terminated_and_long_paths_use_the_verbatim_form() {
        let short = RestartPlan::argument("C:\\a\\b.txt");
        assert_eq!(String::from_utf16_lossy(&short), "C:\\a\\b.txt\0");
        let long_path = format!("C:\\{}", "d".repeat(300));
        let long = RestartPlan::argument(&long_path);
        let text = String::from_utf16_lossy(&long);
        assert!(text.starts_with("\\\\?\\C:\\ddd") && text.ends_with('\0'));
    }

    #[test]
    fn messages_are_sentences() {
        for error in [
            RestartError::Unsupported,
            RestartError::TooMany,
            RestartError::Cancelled,
        ] {
            assert!(error.message().ends_with('.'));
        }
        assert!(RESTART_NOTES.iter().all(|note| note.ends_with('.')));
        assert_eq!(RestartError::Unsupported.code(), ErrorCode::Unsupported);
    }
}
