//! Permanent, handle-relative, depth-first deletion that never follows links.
//!
//! The walk itself is OS-neutral ([`Walker`] over a [`Backend`]); the
//! backends open every child relative to an already-opened parent, delete a
//! link as the link, and report what they could not remove.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, FailureList, PathFailure};
use crate::path::SafeRoot;

#[cfg(target_os = "linux")]
mod linux;
mod restart;
#[cfg(windows)]
mod restart_guard;
#[cfg(windows)]
mod windows;

pub use restart::{
    schedule_at_restart, RestartError, RestartPlan, RestartReport, MAX_RESTART_ENTRIES,
    RESTART_NOTES,
};

/// Progress is reported at most this often.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Waits before each retry of an item another program holds briefly
/// (antivirus scanners and the search indexer).
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(500),
    Duration::from_secs(1),
];
/// Total time one delete may spend waiting on retries, so a tree full of
/// locked files fails in seconds rather than minutes.
const RETRY_BUDGET: Duration = Duration::from_secs(10);
/// A folder whose listing changed under deletion is listed again at most
/// this many times.
const MAX_PASSES: u8 = 3;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteProgress {
    pub items: u64,
    pub bytes: u64,
    pub current: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteReport {
    /// Files, links and folders removed.
    pub items: u64,
    /// Allocated bytes of the removed files.
    pub bytes: u64,
    pub failures: FailureList,
    pub cancelled: bool,
}

impl DeleteReport {
    pub fn is_complete(&self) -> bool {
        !self.cancelled && self.failures.is_empty()
    }
}

/// Removes a verified target permanently.
pub struct Deleter<'a> {
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(DeleteProgress),
    retry_delays: Vec<Duration>,
}

impl<'a> Deleter<'a> {
    pub fn new(cancel: &'a AtomicBool, progress: &'a dyn Fn(DeleteProgress)) -> Self {
        Self {
            cancel,
            progress,
            retry_delays: RETRY_DELAYS.to_vec(),
        }
    }

    /// Replaces the retry waits for items held by another program.
    pub fn with_retry_delays(mut self, delays: Vec<Duration>) -> Self {
        self.retry_delays = delays;
        self
    }

    /// Deletes the target and, for a folder, everything inside it. Blocking.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn remove(&self, root: &SafeRoot) -> DeleteReport {
        #[cfg(windows)]
        let mut backend = windows::WinBackend::new(root);
        #[cfg(target_os = "linux")]
        let mut backend = linux::LinuxBackend::new(root);
        Walker::new(self).run(&mut backend, root.path().as_str())
    }
}

/// Why one item could not be handled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpFailure {
    pub code: ErrorCode,
    pub message: String,
}

impl OpFailure {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// The standard wording for a code.
    pub(crate) fn of(code: ErrorCode) -> Self {
        let message = match code {
            ErrorCode::NotFound => "The item no longer exists.",
            ErrorCode::AccessDenied => "Access was denied. Try again with administrator rights.",
            ErrorCode::InUse => "A running program is using this item. Close it and try again.",
            ErrorCode::TargetChanged => {
                "The item changed while it was being deleted. Refresh and try again."
            }
            ErrorCode::Timeout => "The operation took too long.",
            ErrorCode::TooMany => "There are too many items.",
            ErrorCode::Unsupported => "This item cannot be deleted from here.",
            ErrorCode::Internal => "The item could not be deleted. Check the log for details.",
        };
        Self::new(code, message)
    }
}

/// What opening one entry found.
pub(crate) enum Opened<D, L> {
    Dir(D),
    /// A file or a link, with its allocated bytes.
    Leaf(L, u64),
    /// Already gone: nothing to do and nothing to report.
    Gone,
}

pub(crate) enum DirRemoveError {
    NotEmpty,
    Failed(OpFailure),
}

/// The OS operations the walk needs. `parent` is `None` for the target
/// itself, whose parent the backend takes from the [`SafeRoot`].
pub(crate) trait Backend {
    type Dir;
    type Leaf;
    type Name;

    fn open_root(&mut self) -> Result<Opened<Self::Dir, Self::Leaf>, OpFailure>;
    fn list(&mut self, dir: &Self::Dir) -> Result<Vec<Self::Name>, OpFailure>;
    fn open_child(
        &mut self,
        dir: &Self::Dir,
        name: &Self::Name,
    ) -> Result<Opened<Self::Dir, Self::Leaf>, OpFailure>;
    fn remove_leaf(
        &mut self,
        parent: Option<&Self::Dir>,
        leaf: &Self::Leaf,
    ) -> Result<(), OpFailure>;
    fn remove_dir(
        &mut self,
        parent: Option<&Self::Dir>,
        dir: &Self::Dir,
    ) -> Result<(), DirRemoveError>;
    fn child_path(&self, dir_path: &str, name: &Self::Name) -> String;
}

/// Which mount a Linux folder lives on. Bind mounts of the same file system
/// share `dev`, so the mount id (`statx` `STATX_MNT_ID`, Linux 5.8+) decides
/// when both sides have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct MountKey {
    pub dev: u64,
    pub mount_id: Option<u64>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl MountKey {
    /// Whether `child` is on another mount than the tree being deleted, in
    /// which case it is reported instead of emptied.
    pub(crate) fn crosses_into(self, child: MountKey) -> bool {
        match (self.mount_id, child.mount_id) {
            (Some(root), Some(child_id)) => root != child_id,
            _ => self.dev != child.dev,
        }
    }
}

struct Frame<D, N> {
    dir: D,
    path: String,
    names: Option<Vec<N>>,
    next: usize,
    pass: u8,
    removed: u64,
    failed: u64,
}

impl<D, N> Frame<D, N> {
    fn new(dir: D, path: String) -> Self {
        Self {
            dir,
            path,
            names: None,
            next: 0,
            pass: 1,
            removed: 0,
            failed: 0,
        }
    }
}

pub(crate) struct Walker<'d, 'a> {
    deleter: &'d Deleter<'a>,
    report: DeleteReport,
    last_progress: Option<Instant>,
    retry_left: Cell<Duration>,
}

impl<'d, 'a> Walker<'d, 'a> {
    pub(crate) fn new(deleter: &'d Deleter<'a>) -> Self {
        Self {
            deleter,
            report: DeleteReport::default(),
            last_progress: None,
            retry_left: Cell::new(RETRY_BUDGET),
        }
    }

    fn cancelled(&self) -> bool {
        self.deleter.cancel.load(Ordering::Relaxed)
    }

    fn fail(&mut self, path: &str, failure: OpFailure) {
        self.report.failures.push(PathFailure {
            path: path.to_string(),
            code: failure.code,
            message: failure.message,
        });
    }

    fn removed(&mut self, bytes: u64, path: &str) {
        self.report.items += 1;
        self.report.bytes += bytes;
        let due = self
            .last_progress
            .is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL);
        if due {
            self.last_progress = Some(Instant::now());
            (self.deleter.progress)(DeleteProgress {
                items: self.report.items,
                bytes: self.report.bytes,
                current: Some(path.to_string()),
            });
        }
    }

    /// Runs `op`, retrying while another program holds the item.
    fn with_retry<T>(&self, mut op: impl FnMut() -> Result<T, OpFailure>) -> Result<T, OpFailure> {
        let mut attempt = 0;
        loop {
            match op() {
                Err(failure)
                    if failure.code == ErrorCode::InUse
                        && attempt < self.deleter.retry_delays.len() =>
                {
                    let delay = self.deleter.retry_delays[attempt];
                    if self.cancelled() || self.retry_left.get() < delay {
                        return Err(failure);
                    }
                    self.retry_left.set(self.retry_left.get() - delay);
                    std::thread::sleep(delay);
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    pub(crate) fn run<B: Backend>(mut self, backend: &mut B, root_path: &str) -> DeleteReport {
        let mut frames: Vec<Frame<B::Dir, B::Name>> = Vec::new();
        match self.with_retry(|| backend.open_root()) {
            Err(failure) => self.fail(root_path, failure),
            Ok(Opened::Gone) => {}
            Ok(Opened::Leaf(leaf, bytes)) => {
                match self.with_retry(|| backend.remove_leaf(None, &leaf)) {
                    Ok(()) => self.removed(bytes, root_path),
                    Err(failure) => self.fail(root_path, failure),
                }
            }
            Ok(Opened::Dir(dir)) => frames.push(Frame::new(dir, root_path.to_string())),
        }

        while let Some(top) = frames.last_mut() {
            if self.cancelled() {
                self.report.cancelled = true;
                break;
            }
            if top.names.is_none() {
                match backend.list(&top.dir) {
                    Ok(names) => {
                        top.names = Some(names);
                        top.next = 0;
                    }
                    Err(failure) => {
                        let path = top.path.clone();
                        frames.pop();
                        self.fail(&path, failure);
                        if let Some(parent) = frames.last_mut() {
                            parent.failed += 1;
                        }
                        continue;
                    }
                }
            }
            let names = top.names.as_ref().map_or(0, Vec::len);
            if top.next < names {
                let index = top.next;
                top.next += 1;
                let name = &top.names.as_ref().expect("listed above")[index];
                let child_path = backend.child_path(&top.path, name);
                let opened = self.with_retry(|| backend.open_child(&top.dir, name));
                match opened {
                    Ok(Opened::Gone) => {}
                    Err(failure) => {
                        top.failed += 1;
                        self.fail(&child_path, failure);
                    }
                    Ok(Opened::Leaf(leaf, bytes)) => {
                        let removed =
                            self.with_retry(|| backend.remove_leaf(Some(&top.dir), &leaf));
                        drop(leaf);
                        match removed {
                            Ok(()) => {
                                top.removed += 1;
                                self.removed(bytes, &child_path);
                            }
                            Err(failure) if failure.code == ErrorCode::NotFound => {}
                            Err(failure) => {
                                top.failed += 1;
                                self.fail(&child_path, failure);
                            }
                        }
                    }
                    Ok(Opened::Dir(dir)) => frames.push(Frame::new(dir, child_path)),
                }
                continue;
            }

            let mut frame = frames.pop().expect("a frame is on the stack");
            let parent = frames.last_mut();
            match backend.remove_dir(parent.as_ref().map(|p| &p.dir), &frame.dir) {
                Ok(()) => {
                    if let Some(parent) = parent {
                        parent.removed += 1;
                    }
                    let path = frame.path.clone();
                    drop(frame);
                    self.removed(0, &path);
                }
                // Entries appeared or the file system skipped some while
                // the folder was emptied: list it again.
                Err(DirRemoveError::NotEmpty)
                    if frame.failed == 0 && frame.removed > 0 && frame.pass < MAX_PASSES =>
                {
                    frame.pass += 1;
                    frame.names = None;
                    frame.removed = 0;
                    frames.push(frame);
                }
                Err(error) => {
                    if let Some(parent) = parent {
                        parent.failed += 1;
                    }
                    match error {
                        // A child's failure already explains why the folder stayed.
                        DirRemoveError::NotEmpty if frame.failed > 0 => {}
                        DirRemoveError::NotEmpty => self.fail(
                            &frame.path,
                            OpFailure::new(
                                ErrorCode::InUse,
                                "New items appeared in this folder while it was being deleted.",
                            ),
                        ),
                        DirRemoveError::Failed(failure) => self.fail(&frame.path, failure),
                    }
                }
            }
        }
        drop(frames);

        (self.deleter.progress)(DeleteProgress {
            items: self.report.items,
            bytes: self.report.bytes,
            current: None,
        });
        self.report
    }
}

#[cfg(test)]
mod tests;
