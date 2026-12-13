//! Progress updates and the report returned with every tree.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How often progress is published at most.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub entries: u64,
    pub dirs: u64,
    pub bytes_alloc: u64,
    pub unreadable: u64,
    pub current_dir: String,
    pub elapsed: Duration,
    pub roots_done: u32,
    /// MFT source: records read and the total to read.
    pub records: Option<(u64, u64)>,
}

/// Receives progress at most every [`PROGRESS_INTERVAL`].
pub type ProgressFn = Box<dyn FnMut(&ScanProgress) + Send>;

/// A progress callback that ignores updates.
pub fn no_progress() -> ProgressFn {
    Box::new(|_| {})
}

/// Calls the callback when the interval has passed.
pub(crate) struct Throttle {
    last: Option<Instant>,
}

impl Throttle {
    pub(crate) fn new() -> Self {
        Self { last: None }
    }

    pub(crate) fn due(&mut self) -> bool {
        let now = Instant::now();
        match self.last {
            Some(last) if now.duration_since(last) < PROGRESS_INTERVAL => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanSource {
    #[default]
    Walker,
    NtfsMft,
}

/// Raw MFT read statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MftStats {
    pub records_read: u64,
    pub records_in_use: u64,
    pub corrupt: u64,
    pub torn: u64,
    pub dropped_extensions: u64,
    pub unplaced: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanReport {
    pub source: ScanSource,
    /// Scanned with administrator or root rights; such results are never
    /// saved to the per-user cache.
    pub elevated: bool,
    /// Why the MFT source was not used.
    pub fallback_reason: Option<String>,
    /// MFT only: bytes in named streams, not counted in folders.
    pub alternate_stream_bytes: Option<u64>,
    /// MFT only: bytes in the "NTFS metadata" pseudo-folder.
    pub metadata_bytes: Option<u64>,
    pub entries: u64,
    pub elapsed: Duration,
    pub cancelled: bool,
    pub unreadable: u64,
    pub errors: u64,
    #[serde(default)]
    pub mft: Option<MftStats>,
}
