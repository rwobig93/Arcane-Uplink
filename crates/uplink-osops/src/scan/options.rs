//! What to scan and how.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::model::{BuildLimits, SizeMode};

/// One subtree to walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRoot {
    pub path: PathBuf,
    pub volume_id: String,
    /// Folders below `path` where another mount starts; never descended.
    pub mount_points_to_skip: Vec<String>,
}

impl ScanRoot {
    pub fn new(path: impl Into<PathBuf>, volume_id: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            volume_id: volume_id.into(),
            mount_points_to_skip: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    pub roots: Vec<ScanRoot>,
    /// Worker threads; `None` picks from the storage type.
    pub threads: Option<usize>,
    /// Files whose larger size is at least this are kept by name.
    pub notable_file_min: u64,
    /// At most this many files are kept by name.
    pub notable_file_cap: usize,
    /// Folders past this count fold into their nearest kept ancestor.
    pub max_dir_nodes: usize,
    /// Lowers CPU and I/O priority of the scanning threads.
    pub background_priority: bool,
    pub size_mode: SizeMode,
    /// On cancel, return what was scanned so far instead of `Cancelled`.
    pub keep_partial: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        let limits = BuildLimits::default();
        Self {
            roots: Vec::new(),
            threads: None,
            notable_file_min: limits.notable_file_min,
            notable_file_cap: limits.notable_file_cap,
            max_dir_nodes: limits.max_dir_nodes,
            background_priority: true,
            size_mode: SizeMode::Allocated,
            keep_partial: false,
        }
    }
}

impl ScanOptions {
    pub fn for_roots(roots: Vec<ScanRoot>) -> Self {
        Self {
            roots,
            ..Self::default()
        }
    }

    pub fn limits(&self) -> BuildLimits {
        BuildLimits {
            notable_file_min: self.notable_file_min,
            notable_file_cap: self.notable_file_cap.max(1),
            max_dir_nodes: self.max_dir_nodes.max(1),
            size_mode: self.size_mode,
        }
    }
}

/// Shared cancel flag for a scan; clones observe the same flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn flag(&self) -> &AtomicBool {
        &self.0
    }
}
