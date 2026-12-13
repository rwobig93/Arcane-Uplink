//! The wire format between the elevated MFT scan helper and the app: a
//! little-endian `u32` length followed by one MessagePack [`ScanFrame`].
//!
//! Both sides use this one implementation. The reader treats every byte as
//! untrusted: the length is checked before anything is allocated, names are
//! re-validated and the total number of facts is capped.

#![forbid(unsafe_code)]

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

use super::attr::MAX_NAME_UNITS;
use super::facts::{MftFactBatch, MAX_BATCH_BYTES, MAX_BATCH_FACTS};

/// Largest encoded frame: a full batch plus the frame's own tag.
pub const MAX_FRAME_BYTES: usize = MAX_BATCH_BYTES + 1024;
/// Most facts one scan may send; far above any real volume's record count.
pub const MAX_TOTAL_FACTS: u64 = 64 * 1024 * 1024;
/// Most names one fact may carry (hard links).
const MAX_NAMES_PER_FACT: usize = 1024;

/// What the reader shows the user when a frame is refused.
pub const UNREADABLE_REASON: &str =
    "The fast scan sent data Arcane Uplink could not read. Scanned normally";

/// Progress of the read inside the helper.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameProgress {
    pub records_read: u64,
    pub records_total: u64,
}

/// One message from the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScanFrame {
    Progress(FrameProgress),
    Batch(MftFactBatch),
    Done {
        records: u64,
        corrupt: u64,
        torn: u64,
    },
    /// The helper could not read the volume; `reason` is shown to the user.
    Failed {
        reason: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("the pipe failed: {0}")]
    Io(#[from] io::Error),
    #[error("a frame of {0} bytes is over the limit")]
    TooLarge(u64),
    #[error("the stream ended inside a frame")]
    Truncated,
    #[error("a frame could not be decoded: {0}")]
    Decode(String),
    #[error("a frame broke the format rules: {0}")]
    Invalid(&'static str),
    #[error("more facts than any volume has")]
    TooManyFacts,
}

impl FrameError {
    /// The sentence shown when a frame from the helper is refused.
    pub fn reason(&self) -> String {
        UNREADABLE_REASON.to_string()
    }
}

/// Writes frames; any error means the reader went away.
pub struct FrameWriter<W: Write> {
    inner: W,
}

impl<W: Write> FrameWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner }
    }

    pub fn write(&mut self, frame: &ScanFrame) -> Result<(), FrameError> {
        let bytes = rmp_serde::to_vec(frame).map_err(|e| FrameError::Decode(e.to_string()))?;
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge(bytes.len() as u64));
        }
        let len = u32::try_from(bytes.len()).map_err(|_| FrameError::TooLarge(u64::MAX))?;
        self.inner.write_all(&len.to_le_bytes())?;
        self.inner.write_all(&bytes)?;
        self.inner.flush()?;
        Ok(())
    }

    /// Writes a batch, split first if it would not fit one frame.
    pub fn write_batch(&mut self, batch: MftFactBatch) -> Result<(), FrameError> {
        let fits = batch
            .encode()
            .is_ok_and(|bytes| bytes.len() + 64 <= MAX_FRAME_BYTES);
        if fits {
            return self.write(&ScanFrame::Batch(batch));
        }
        for part in batch.split_to_fit() {
            self.write(&ScanFrame::Batch(part))?;
        }
        Ok(())
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

/// Reads and validates frames from an untrusted stream.
pub struct FrameReader<R: Read> {
    inner: R,
    facts: u64,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner, facts: 0 }
    }

    /// Facts accepted so far.
    pub fn facts(&self) -> u64 {
        self.facts
    }

    /// The next frame; `Ok(None)` when the stream ends cleanly between
    /// frames.
    pub fn next_frame(&mut self) -> Result<Option<ScanFrame>, FrameError> {
        let mut len = [0u8; 4];
        match read_full(&mut self.inner, &mut len)? {
            0 => return Ok(None),
            4 => {}
            _ => return Err(FrameError::Truncated),
        }
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge(len as u64));
        }
        if len == 0 {
            return Err(FrameError::Invalid("empty frame"));
        }
        let mut bytes = vec![0u8; len];
        if read_full(&mut self.inner, &mut bytes)? != len {
            return Err(FrameError::Truncated);
        }
        let frame: ScanFrame =
            rmp_serde::from_slice(&bytes).map_err(|e| FrameError::Decode(e.to_string()))?;
        if let ScanFrame::Batch(batch) = &frame {
            validate_batch(batch)?;
            self.facts += batch.facts.len() as u64;
            if self.facts > MAX_TOTAL_FACTS {
                return Err(FrameError::TooManyFacts);
            }
        }
        if let ScanFrame::Failed { reason } = &frame {
            if reason.len() > 1024 || reason.chars().any(char::is_control) {
                return Err(FrameError::Invalid("failure reason"));
            }
        }
        Ok(Some(frame))
    }
}

/// Reads until `buf` is full or the stream ends; returns the bytes read.
fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize, FrameError> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // A closed pipe at a frame boundary is a clean end.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Err(error) => return Err(FrameError::Io(error)),
        }
    }
    Ok(filled)
}

/// The rules a batch from another process must meet before it reaches the
/// tree builder.
pub fn validate_batch(batch: &MftFactBatch) -> Result<(), FrameError> {
    if batch.facts.len() > MAX_BATCH_FACTS {
        return Err(FrameError::Invalid("too many facts in one batch"));
    }
    for fact in &batch.facts {
        if fact.names.len() > MAX_NAMES_PER_FACT {
            return Err(FrameError::Invalid("too many names"));
        }
        for name in &fact.names {
            let bad_unit = name
                .name
                .iter()
                .any(|&unit| unit == 0 || unit == u16::from(b'\\') || unit == u16::from(b'/'));
            if name.name.is_empty() || name.name.len() > MAX_NAME_UNITS || bad_unit {
                return Err(FrameError::Invalid("file name"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::scan::model::BuildLimits;
    use crate::scan::ntfs::facts::{FactName, MftFact, Sizes};
    use crate::scan::ntfs::MftTreeBuilder;

    fn name(parent: u64, text: &str) -> FactName {
        FactName {
            parent,
            parent_seq: if parent == 5 { 5 } else { 1 },
            namespace: 1,
            name: text.encode_utf16().collect(),
        }
    }

    fn fixture_batches() -> Vec<MftFactBatch> {
        let root = MftFact {
            frn: 5,
            seq: 5,
            is_dir: true,
            names: vec![name(5, ".")],
            si_attrs: Some(0x10),
            ..MftFact::default()
        };
        let mut facts = vec![root];
        for dir in 0..20u64 {
            let frn = 100 + dir;
            facts.push(MftFact {
                frn,
                seq: 1,
                is_dir: true,
                names: vec![name(5, &format!("folder {dir}"))],
                si_attrs: Some(0x10),
                ..MftFact::default()
            });
            for file in 0..300u64 {
                facts.push(MftFact {
                    frn: 10_000 + dir * 1000 + file,
                    seq: 1,
                    names: vec![name(frn, &format!("file {file}.bin"))],
                    unnamed: Some(Sizes {
                        alloc: 4096 * (file + 1),
                        logical: 4000 * (file + 1),
                    }),
                    si_attrs: Some(0x20),
                    ..MftFact::default()
                });
            }
        }
        facts
            .chunks(1000)
            .map(|chunk| MftFactBatch {
                facts: chunk.to_vec(),
                corrupt: 1,
                torn: 0,
                records_read: chunk.len() as u32,
            })
            .collect()
    }

    fn build(batches: impl IntoIterator<Item = MftFactBatch>) -> crate::scan::TreeSnapshot {
        let mut builder = MftTreeBuilder::new(Path::new("C:\\"), "vol", BuildLimits::default());
        for batch in batches {
            builder.push(batch);
        }
        builder.finish().0.snapshot()
    }

    fn encode(frames: &[ScanFrame]) -> Vec<u8> {
        let mut writer = FrameWriter::new(Vec::new());
        for frame in frames {
            writer.write(frame).unwrap();
        }
        writer.into_inner()
    }

    #[test]
    fn a_round_trip_builds_the_same_tree_as_direct_feeding() {
        let batches = fixture_batches();
        let mut writer = FrameWriter::new(Vec::new());
        writer
            .write(&ScanFrame::Progress(FrameProgress {
                records_read: 0,
                records_total: 6025,
            }))
            .unwrap();
        for batch in batches.clone() {
            writer.write_batch(batch).unwrap();
        }
        writer
            .write(&ScanFrame::Done {
                records: 6021,
                corrupt: 7,
                torn: 0,
            })
            .unwrap();
        let bytes = writer.into_inner();

        let mut reader = FrameReader::new(bytes.as_slice());
        let mut received = Vec::new();
        let mut done = false;
        while let Some(frame) = reader.next_frame().unwrap() {
            match frame {
                ScanFrame::Batch(batch) => received.push(batch),
                ScanFrame::Done { .. } => done = true,
                ScanFrame::Progress(_) | ScanFrame::Failed { .. } => {}
            }
        }
        assert!(done);
        assert_eq!(reader.facts(), 6021);
        assert_eq!(build(received), build(batches));
    }

    #[test]
    fn an_oversized_length_is_refused_before_allocating() {
        let mut bytes = (u32::MAX).to_le_bytes().to_vec();
        bytes.extend_from_slice(&[0u8; 16]);
        let error = FrameReader::new(bytes.as_slice()).next_frame().unwrap_err();
        assert!(matches!(error, FrameError::TooLarge(len) if len == u64::from(u32::MAX)));
        let just_over = (MAX_FRAME_BYTES as u32 + 1).to_le_bytes();
        assert!(matches!(
            FrameReader::new(just_over.as_slice()).next_frame(),
            Err(FrameError::TooLarge(_))
        ));
        assert_eq!(error.reason(), UNREADABLE_REASON);
    }

    #[test]
    fn truncated_frames_and_garbage_are_refused() {
        let bytes = encode(&[ScanFrame::Done {
            records: 1,
            corrupt: 0,
            torn: 0,
        }]);
        for cut in [1, 3, 5, bytes.len() - 1] {
            let error = FrameReader::new(&bytes[..cut]).next_frame().unwrap_err();
            assert!(matches!(error, FrameError::Truncated), "cut {cut}");
        }
        let mut garbage = 8u32.to_le_bytes().to_vec();
        garbage.extend_from_slice(&[0xc1; 8]);
        assert!(matches!(
            FrameReader::new(garbage.as_slice()).next_frame(),
            Err(FrameError::Decode(_))
        ));
        assert!(FrameReader::new(&[][..]).next_frame().unwrap().is_none());
    }

    #[test]
    fn bad_names_are_refused() {
        let long = "x".repeat(MAX_NAME_UNITS + 1);
        for bad in [long.as_str(), "a\\b", "a/b", "a\0b", ""] {
            let batch = MftFactBatch {
                facts: vec![MftFact {
                    frn: 30,
                    seq: 1,
                    names: vec![name(5, bad)],
                    ..MftFact::default()
                }],
                ..MftFactBatch::default()
            };
            let bytes = encode(&[ScanFrame::Batch(batch)]);
            assert!(
                matches!(
                    FrameReader::new(bytes.as_slice()).next_frame(),
                    Err(FrameError::Invalid(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_failure_reason_with_control_characters_is_refused() {
        let bytes = encode(&[ScanFrame::Failed {
            reason: "line one\nline two".into(),
        }]);
        assert!(matches!(
            FrameReader::new(bytes.as_slice()).next_frame(),
            Err(FrameError::Invalid(_))
        ));
    }
}
