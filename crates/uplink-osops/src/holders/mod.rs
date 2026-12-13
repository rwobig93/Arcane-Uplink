//! Which processes hold files or folders open, and (Linux) files that were
//! deleted but still use space because a process keeps them open.
//!
//! Results are honest about their gaps: every report carries the
//! [`HolderLimit`]s that applied, so a partial list is never presented as
//! complete.

use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::path::LocalPath;
use crate::start_time::StartTime;

pub mod procscan;
pub mod restart_manager;
#[cfg(windows)]
mod windows;

/// Files registered with or compared against, at most.
pub const DEFAULT_FILE_CAP: usize = 10_000;
/// Paths listed under one holder, at most.
pub const MAX_PATHS_PER_HOLDER: usize = 20;
/// Deleted-but-open files listed, at most.
pub const MAX_DELETED_OPEN: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HolderKind {
    OpenFile,
    MappedImage,
    WorkingDirectory,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub pid: u32,
    pub start: StartTime,
    pub name: String,
    pub exe_path: Option<String>,
    pub user: Option<String>,
    pub services: Vec<String>,
    pub kind: HolderKind,
    /// What the holder has open, or a description such as "One or more
    /// files in C:\x" when the OS does not say which file.
    pub paths: Vec<String>,
    pub critical: bool,
}

/// A known gap in a holder lookup, shown to the user verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "limit", rename_all = "snake_case")]
pub enum HolderLimit {
    /// Windows Restart Manager does not report a folder that a program only
    /// browses or uses as its working folder.
    FolderBrowsingNotDetected,
    /// Processes the caller cannot inspect.
    OtherUsersHidden { count: u64 },
    /// Windows without administrator rights may not see other users' programs.
    OtherUsersMayBeHidden,
    /// The lookup stopped after this many files.
    FileCap { cap: u64 },
    /// Some batches of files could not be checked.
    LookupFailed { files: u64 },
}

impl HolderLimit {
    pub fn message(&self) -> String {
        match self {
            Self::FolderBrowsingNotDetected => {
                "Folders a program is only browsing are not detected on Windows.".to_string()
            }
            Self::OtherUsersHidden { count } => format!(
                "{count} processes of other users could not be checked. Try again with administrator rights to include them."
            ),
            Self::OtherUsersMayBeHidden => {
                "Processes of other users are not visible without administrator rights.".to_string()
            }
            Self::FileCap { cap } => format!("Stopped after {cap} files. Programs holding other files are not listed."),
            Self::LookupFailed { files } => format!("{files} files could not be checked."),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolderReport {
    pub holders: Vec<Holder>,
    pub scanned_files: u64,
    pub truncated: bool,
    pub limits: Vec<HolderLimit>,
}

impl HolderReport {
    /// The limits as user-facing lines.
    pub fn limit_messages(&self) -> Vec<String> {
        self.limits.iter().map(HolderLimit::message).collect()
    }
}

/// Finds the processes holding any of `paths`, or anything inside the
/// folders among them.
pub struct HolderQuery {
    paths: Vec<LocalPath>,
    file_cap: usize,
}

impl HolderQuery {
    pub fn new(paths: &[LocalPath]) -> Self {
        Self {
            paths: paths.to_vec(),
            file_cap: DEFAULT_FILE_CAP,
        }
    }

    pub fn with_file_cap(mut self, cap: usize) -> Self {
        self.file_cap = cap;
        self
    }

    pub fn paths(&self) -> &[LocalPath] {
        &self.paths
    }

    pub fn file_cap(&self) -> usize {
        self.file_cap
    }

    /// Blocking.
    pub fn find(&self, cancel: &AtomicBool) -> HolderReport {
        #[cfg(windows)]
        return windows::find(self, cancel);
        #[cfg(not(windows))]
        {
            let targets: Vec<String> = self.paths.iter().map(|p| p.as_str().to_string()).collect();
            procscan::scan_holders(&procscan::SystemProc, &targets, cancel)
        }
    }
}

/// A process holding a deleted file open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFd {
    pub pid: u32,
    pub start: StartTime,
    pub name: String,
    pub fd: u32,
}

/// A deleted file that still uses space, with every process holding it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedOpen {
    pub path: String,
    pub bytes: u64,
    pub holders: Vec<OpenFd>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HolderError {
    #[error("{0}")]
    Unsupported(&'static str),
}

pub struct DeletedOpenScan;

impl DeletedOpenScan {
    /// Linux only. Sorted by size, largest first, at most
    /// [`MAX_DELETED_OPEN`] entries. Blocking.
    pub fn run(cancel: &AtomicBool) -> Result<Vec<DeletedOpen>, HolderError> {
        #[cfg(target_os = "linux")]
        return Ok(procscan::scan_deleted_open(&procscan::SystemProc, cancel));
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cancel;
            Err(HolderError::Unsupported(
                "Windows does not list deleted files that are still open.",
            ))
        }
    }
}

/// Strips the ` (deleted)` marker the kernel appends to unlinked files.
pub fn strip_deleted_suffix(path: &str) -> (&str, bool) {
    match path.strip_suffix(" (deleted)") {
        Some(stripped) => (stripped, true),
        None => (path, false),
    }
}

/// Whether `path` is `target` or inside it, by whole segments, so
/// `/data/ab` is not inside `/data/a`. Windows compares case-insensitively.
pub fn prefix_match(path: &str, target: &str, windows: bool) -> bool {
    let separator = if windows { '\\' } else { '/' };
    let target = target.trim_end_matches(separator);
    if target.is_empty() {
        return path.starts_with(separator);
    }
    let (path, target) = if windows {
        (path.to_lowercase(), target.to_lowercase())
    } else {
        (path.to_string(), target.to_string())
    };
    path == target
        || path
            .strip_prefix(&target)
            .is_some_and(|rest| rest.starts_with(separator))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matching_respects_segments() {
        assert!(prefix_match("/data/a/x", "/data/a", false));
        assert!(prefix_match("/data/a", "/data/a/", false));
        assert!(!prefix_match("/data/ab/x", "/data/a", false));
        assert!(!prefix_match("/Data/a/x", "/data/a", false));
        assert!(prefix_match("C:\\Data\\A\\x.txt", "c:\\data\\a", true));
        assert!(!prefix_match("C:\\Data\\AB", "C:\\Data\\A", true));
    }

    #[test]
    fn the_deleted_suffix_is_stripped() {
        assert_eq!(strip_deleted_suffix("/tmp/x (deleted)"), ("/tmp/x", true));
        assert_eq!(strip_deleted_suffix("/tmp/x"), ("/tmp/x", false));
    }

    #[test]
    fn limit_messages_are_sentences() {
        let limits = [
            HolderLimit::FolderBrowsingNotDetected,
            HolderLimit::OtherUsersHidden { count: 3 },
            HolderLimit::OtherUsersMayBeHidden,
            HolderLimit::FileCap { cap: 10_000 },
            HolderLimit::LookupFailed { files: 5 },
        ];
        for limit in limits {
            assert!(limit.message().ends_with('.'), "{limit:?}");
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn deleted_open_scan_is_linux_only() {
        let result = DeletedOpenScan::run(&AtomicBool::new(false));
        assert!(matches!(result, Err(HolderError::Unsupported(_))));
    }
}
