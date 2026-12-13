//! Disk usage scanning: a fast, memory-bounded, cancellable folder tree
//! with sizes, the files that matter for space and an honest account of
//! what could not be read.
//!
//! Two sources build the same [`ScanTree`] through [`ScanTreeBuilder`]:
//! the parallel directory walker (the default, everywhere) and the NTFS
//! MFT reader ([`ntfs`], local NTFS volumes with administrator rights).

pub mod measure;
pub mod model;
pub mod ntfs;
pub mod options;
pub mod persist;
pub mod progress;
pub mod reparse;
pub mod walker;

#[cfg(not(windows))]
mod linux;
#[cfg(windows)]
mod windows;

use std::sync::Arc;

pub use measure::{measure, MeasureCaps, MeasuredFile, MeasuredNode, MeasuredTree};
pub use model::{
    BuildLimits, DirFlags, DirId, DirNode, ExtStat, FileFlags, FileId, FileNode, NameUnit, NodeRef,
    ReplaceError, RootInfo, ScanFailure, ScanTree, ScanTreeBuilder, SizeMode, Totals, TreeSnapshot,
};
pub use options::{CancelToken, ScanOptions, ScanRoot};
pub use progress::{
    no_progress, MftStats, ProgressFn, ScanProgress, ScanReport, ScanSource, PROGRESS_INTERVAL,
};
pub use walker::{
    DirEnumerator, FakeEnumerator, ListError, RawEntry, RawKind, RawListing, RootFacts, ScanError,
    ScanOutcome,
};

/// The walker's directory enumerator for this OS.
#[cfg(windows)]
pub type PlatformEnumerator = windows::WindowsEnumerator;
#[cfg(not(windows))]
pub type PlatformEnumerator = linux::LinuxEnumerator;

/// Runs walker scans. Every call blocks; run it on a blocking thread.
pub struct Scanner;

impl Scanner {
    /// Scans `options.roots` with the platform enumerator. A cancel returns
    /// [`ScanError::Cancelled`] within about 50 ms unless
    /// `options.keep_partial` is set.
    pub fn scan(
        options: ScanOptions,
        cancel: CancelToken,
        progress: ProgressFn,
    ) -> Result<ScanOutcome, ScanError> {
        walker::scan_detached(
            Arc::new(PlatformEnumerator::new()),
            options,
            cancel,
            progress,
        )
    }

    pub fn scan_with<E: DirEnumerator>(
        enumerator: Arc<E>,
        options: ScanOptions,
        cancel: CancelToken,
        progress: ProgressFn,
    ) -> Result<ScanOutcome, ScanError> {
        walker::scan_detached(enumerator, options, cancel, progress)
    }

    /// Rescans one folder of `tree` with the walker and merges the result
    /// in place. On a tree from the MFT source the folder becomes walker
    /// data, so folders the user cannot read show as unreadable there.
    /// `options.roots` only contributes mount points to skip.
    pub fn rescan(
        tree: &mut ScanTree,
        id: DirId,
        options: ScanOptions,
        cancel: CancelToken,
        progress: ProgressFn,
    ) -> Result<ScanReport, ScanError> {
        Self::rescan_with(
            Arc::new(PlatformEnumerator::new()),
            tree,
            id,
            options,
            cancel,
            progress,
        )
    }

    pub fn rescan_with<E: DirEnumerator>(
        enumerator: Arc<E>,
        tree: &mut ScanTree,
        id: DirId,
        options: ScanOptions,
        cancel: CancelToken,
        progress: ProgressFn,
    ) -> Result<ScanReport, ScanError> {
        if !tree.contains(id) {
            return Err(ScanError::Internal(
                "the folder is no longer part of the scan".into(),
            ));
        }
        if tree
            .node(id)
            .flags
            .intersects(DirFlags::SYSTEM_METADATA | DirFlags::UNPLACED)
        {
            return Err(ScanError::Internal(
                "this group is not a folder on disk and cannot be rescanned".into(),
            ));
        }
        let mut root = id;
        while let Some(parent) = tree.node(root).parent() {
            root = parent;
        }
        let volume_id = tree
            .roots()
            .iter()
            .find(|info| info.dir == root)
            .map(|info| info.volume_id.clone())
            .unwrap_or_default();
        let skip = options
            .roots
            .iter()
            .flat_map(|root| root.mount_points_to_skip.iter().cloned())
            .collect();
        let options = ScanOptions {
            roots: vec![ScanRoot {
                path: tree.path(id),
                volume_id,
                mount_points_to_skip: skip,
            }],
            notable_file_min: options.notable_file_min.min(tree.notable_min()),
            size_mode: tree.size_mode(),
            ..options
        };
        let outcome = walker::scan_detached(enumerator, options, cancel, progress)?;
        tree.replace_subtree(id, outcome.tree)
            .map_err(|error| ScanError::Internal(error.to_string()))?;
        Ok(outcome.report)
    }
}

/// Whether this process runs with administrator (Windows, elevated token)
/// or root (Linux) rights.
pub fn process_elevated() -> bool {
    #[cfg(windows)]
    {
        windows::is_elevated()
    }
    #[cfg(not(windows))]
    {
        linux::is_elevated()
    }
}

pub(crate) fn lower_thread_priority() {
    #[cfg(windows)]
    windows::lower_thread_priority();
    #[cfg(not(windows))]
    linux::lower_thread_priority();
}
