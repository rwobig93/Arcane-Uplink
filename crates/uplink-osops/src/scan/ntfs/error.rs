//! Errors of the MFT source: per-record problems that are skipped and
//! counted, and whole-scan failures that send the caller to the walker.

#![forbid(unsafe_code)]

/// Why one record could not be used. Never fatal on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    #[error("bad record signature")]
    BadSignature,
    #[error("torn record (update sequence mismatch)")]
    Torn,
    #[error("record buffer has the wrong size")]
    Truncated,
    #[error("bad update sequence array")]
    BadUpdateSequence,
    #[error("bad record header")]
    BadHeader,
    #[error("bad attribute")]
    BadAttribute,
    #[error("too many attributes")]
    TooManyAttributes,
    #[error("bad data run list")]
    BadRunList,
}

/// Why the MFT source could not scan a volume.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MftError {
    #[error("the drive is not formatted with NTFS")]
    NotNtfs,
    #[error("only fixed internal drives are read directly")]
    NotFixed,
    #[error("USB drives are not read directly")]
    Usb,
    #[error("administrator rights are needed to read the drive directly")]
    AccessDenied,
    #[error("the drive could not be opened ({0})")]
    Open(String),
    #[error("the file table layout is not as expected ({0})")]
    Layout(String),
    #[error("too many damaged records ({bad} of {total})")]
    TooManyBadRecords { bad: u64, total: u64 },
    #[error("a read failed ({0})")]
    Io(String),
    #[error("the scan was cancelled")]
    Cancelled,
    #[error("the results could not be decoded ({0})")]
    Decode(String),
    #[error("reading the file table directly is only available on Windows")]
    Unsupported,
}

impl MftError {
    /// The sentence shown when the scan falls back to the walker.
    pub fn reason(&self) -> String {
        format!("This drive's file table could not be read: {self}. Scanned normally")
    }
}
