//! The NTFS MFT source: reads a local NTFS volume's Master File Table
//! directly and builds the same [`ScanTree`](super::ScanTree) the walker
//! does, several times faster on whole-drive scans and with nothing
//! unreadable.
//!
//! Split so the reading can run in an elevated process and the building in
//! the unelevated app: [`MftScan::facts`] streams [`MftFactBatch`]es
//! (MessagePack via [`MftFactBatch::encode`]), and [`MftTreeBuilder`] turns
//! them into a tree. [`MftScan::run`] does both in one already elevated
//! process. Every parsing module forbids `unsafe`; only the Windows volume
//! reader calls Win32.

pub mod attr;
pub mod build;
pub mod error;
pub mod facts;
#[doc(hidden)]
pub mod fixture;
pub mod frame;
pub mod layout;
pub mod record;
pub mod runlist;
#[cfg(windows)]
pub mod volume;

pub use build::{MftTreeBuilder, METADATA_FOLDER, UNPLACED_FOLDER};
pub use error::{MftError, RecordError};
pub use facts::{MftFact, MftFactBatch};
pub use frame::{FrameError, FrameProgress, FrameReader, FrameWriter, ScanFrame};
pub use layout::{check_volume, MftLayout, VolumeFacts};

use super::options::{CancelToken, ScanOptions};
use super::progress::ProgressFn;
use super::walker::ScanOutcome;
use crate::volumes::Volume;

/// Entry points of the MFT source.
pub struct MftScan;

impl MftScan {
    /// Reads and parses `volume`'s MFT, yielding fact batches. Blocking per
    /// item; needs administrator rights.
    #[cfg(windows)]
    pub fn facts(
        volume: &Volume,
        cancel: CancelToken,
        progress: ProgressFn,
    ) -> Result<volume::FactStream, MftError> {
        Ok(volume::NtfsVolume::open(volume)?.into_facts(cancel, progress))
    }

    /// Reads `volume` and builds the tree in this process. Blocking.
    #[cfg(windows)]
    pub fn run(
        volume: &Volume,
        options: &ScanOptions,
        cancel: CancelToken,
        progress: ProgressFn,
    ) -> Result<ScanOutcome, MftError> {
        let reader = volume::NtfsVolume::open(volume)?;
        let mut builder =
            MftTreeBuilder::new(reader.root_path(), reader.volume_id(), options.limits());
        builder.reserve_records(reader.layout().record_count);
        for batch in reader.into_facts(cancel, progress) {
            builder.push(batch?);
        }
        let (tree, report) = builder.finish();
        Ok(ScanOutcome { tree, report })
    }

    #[cfg(not(windows))]
    pub fn run(
        _volume: &Volume,
        _options: &ScanOptions,
        _cancel: CancelToken,
        _progress: ProgressFn,
    ) -> Result<ScanOutcome, MftError> {
        Err(MftError::Unsupported)
    }
}
