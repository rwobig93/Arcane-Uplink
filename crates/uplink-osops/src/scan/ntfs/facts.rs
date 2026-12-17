//! Compact per-record facts: what the tree builder needs from each in-use
//! record. Batches of facts are the unit an elevated reader streams to an
//! unelevated builder.

#![forbid(unsafe_code)]

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::attr::{self, DataSizes, StreamSizes};
use super::error::{MftError, RecordError};
use super::record::{FileRecord, Geometry};

/// Facts per batch at most.
pub const MAX_BATCH_FACTS: usize = 4_096;
/// Encoded batch size at most.
pub const MAX_BATCH_BYTES: usize = 1024 * 1024;

const WOF_STREAM: &str = "WofCompressedData";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactName {
    pub parent: u64,
    pub parent_seq: u16,
    pub namespace: u8,
    pub name: Vec<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Sizes {
    pub alloc: u64,
    pub logical: u64,
}

impl From<StreamSizes> for Sizes {
    fn from(sizes: StreamSizes) -> Self {
        Self {
            alloc: sizes.alloc,
            logical: sizes.logical,
        }
    }
}

/// What one in-use record says about its file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MftFact {
    pub frn: u64,
    pub seq: u16,
    /// `(record, sequence)` of the base record for extension records.
    pub base: Option<(u64, u16)>,
    pub is_dir: bool,
    pub names: Vec<FactName>,
    /// The default stream's sizes from its VCN-0 piece.
    pub unnamed: Option<Sizes>,
    /// Allocated bytes of named streams (alternate data streams, `$J`).
    pub named_alloc: u64,
    /// Allocated bytes of the `WofCompressedData` stream.
    pub wof_alloc: u64,
    pub reparse_tag: Option<u32>,
    pub volume_mount: bool,
    /// `$STANDARD_INFORMATION` attributes (base records only).
    pub si_attrs: Option<u32>,
}

/// Facts from a run of records with the damaged and torn counts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MftFactBatch {
    pub facts: Vec<MftFact>,
    pub corrupt: u32,
    pub torn: u32,
    /// Records examined (in use per the bitmap) to produce this batch.
    pub records_read: u32,
}

impl MftFactBatch {
    /// MessagePack encoding, refusing batches over [`MAX_BATCH_BYTES`].
    pub fn encode(&self) -> Result<Vec<u8>, MftError> {
        let bytes = rmp_serde::to_vec(self).map_err(|e| MftError::Decode(e.to_string()))?;
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(MftError::Decode("batch too large".into()));
        }
        Ok(bytes)
    }

    /// Decodes a batch from another process, enforcing the size and count
    /// caps and the name length limit.
    pub fn decode(bytes: &[u8]) -> Result<Self, MftError> {
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(MftError::Decode("batch too large".into()));
        }
        let batch: Self =
            rmp_serde::from_slice(bytes).map_err(|e| MftError::Decode(e.to_string()))?;
        let names_ok = batch.facts.iter().all(|fact| {
            fact.names.len() <= 1024
                && fact
                    .names
                    .iter()
                    .all(|name| !name.name.is_empty() && name.name.len() <= attr::MAX_NAME_UNITS)
        });
        if batch.facts.len() > MAX_BATCH_FACTS || !names_ok {
            return Err(MftError::Decode("batch out of bounds".into()));
        }
        Ok(batch)
    }

    /// Splits into batches that each encode within [`MAX_BATCH_BYTES`].
    pub fn split_to_fit(self) -> Vec<MftFactBatch> {
        let estimate = |fact: &MftFact| {
            64 + fact
                .names
                .iter()
                .map(|name| 16 + name.name.len() * 3)
                .sum::<usize>()
        };
        let mut out = Vec::new();
        let mut current = MftFactBatch {
            corrupt: self.corrupt,
            torn: self.torn,
            records_read: self.records_read,
            ..Default::default()
        };
        let mut bytes = 0usize;
        for fact in self.facts {
            let size = estimate(&fact);
            if !current.facts.is_empty()
                && (current.facts.len() >= MAX_BATCH_FACTS || bytes + size > MAX_BATCH_BYTES / 2)
            {
                out.push(std::mem::take(&mut current));
                bytes = 0;
            }
            bytes += size;
            current.facts.push(fact);
        }
        out.push(current);
        out
    }
}

/// The facts of one record; `Ok(None)` for a record not in use.
pub fn fact_from_record(
    number: u64,
    buf: &mut [u8],
    geometry: Geometry,
) -> Result<Option<MftFact>, RecordError> {
    let record = FileRecord::parse(number, buf, geometry)?;
    let header = record.header;
    if !header.in_use {
        return Ok(None);
    }
    let mut fact = MftFact {
        frn: number,
        seq: header.sequence,
        base: header.base.map(|base| (base.record, base.sequence)),
        is_dir: header.is_dir,
        ..MftFact::default()
    };
    for attribute in record.attributes() {
        let attribute = attribute?;
        match attribute.kind {
            attr::STANDARD_INFORMATION => {
                fact.si_attrs = Some(attr::standard_information(&attribute)?);
            }
            attr::FILE_NAME => {
                let name = attr::file_name(&attribute)?;
                fact.names.push(FactName {
                    parent: name.parent.record,
                    parent_seq: name.parent.sequence,
                    namespace: name.namespace,
                    name: name.name,
                });
            }
            attr::DATA => {
                let DataSizes::Known(sizes) = attr::data_sizes(&attribute)? else {
                    continue;
                };
                if !attribute.has_name() {
                    fact.unnamed = Some(sizes.into());
                } else if attribute.name()? == WOF_STREAM.encode_utf16().collect::<Vec<_>>() {
                    fact.wof_alloc += sizes.alloc;
                } else {
                    fact.named_alloc += sizes.alloc;
                }
            }
            attr::REPARSE_POINT => {
                let reparse = attr::reparse_point(&attribute)?;
                fact.reparse_tag = Some(reparse.tag);
                fact.volume_mount = reparse.volume_mount;
            }
            _ => {}
        }
    }
    Ok(Some(fact))
}

/// Whether record `index` is marked in use in an MFT bitmap; records past
/// the bitmap count as in use so nothing is silently skipped.
pub fn bitmap_in_use(bitmap: &[u8], index: u64) -> bool {
    let byte = (index / 8) as usize;
    bitmap
        .get(byte)
        .is_none_or(|bits| bits & (1 << (index % 8)) != 0)
}

/// Parses every record of a chunk in parallel. `first_record` is the
/// number of the chunk's first record; free records per `bitmap` are
/// skipped.
pub fn parse_chunk(
    chunk: &mut [u8],
    first_record: u64,
    geometry: Geometry,
    bitmap: &[u8],
) -> MftFactBatch {
    let results: Vec<Result<Option<MftFact>, RecordError>> = chunk
        .par_chunks_exact_mut(geometry.record_size)
        .enumerate()
        .filter_map(|(index, buf)| {
            let number = first_record + index as u64;
            bitmap_in_use(bitmap, number).then(|| fact_from_record(number, buf, geometry))
        })
        .collect();
    let mut batch = MftFactBatch {
        records_read: results.len() as u32,
        ..MftFactBatch::default()
    };
    for result in results {
        match result {
            Ok(Some(fact)) => batch.facts.push(fact),
            Ok(None) => {}
            Err(RecordError::Torn) => batch.torn += 1,
            Err(_) => batch.corrupt += 1,
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::super::fixture::RecordBuilder;
    use super::*;

    #[test]
    fn sizes_follow_the_default_stream_rules() {
        let g = Geometry::new(1024);
        let mut resident = RecordBuilder::new(1024, 30)
            .file_name(5, 5, 1, "small.txt")
            .resident_data(b"hello")
            .build();
        let fact = fact_from_record(30, &mut resident, g).unwrap().unwrap();
        assert_eq!(
            fact.unnamed,
            Some(Sizes {
                alloc: 0,
                logical: 5
            })
        );

        let mut sparse = RecordBuilder::new(1024, 31)
            .file_name(5, 5, 1, "sparse.bin")
            .non_resident_data(None, 0, 1 << 30, 1 << 30, Some(4096))
            .build();
        let fact = fact_from_record(31, &mut sparse, g).unwrap().unwrap();
        assert_eq!(
            fact.unnamed,
            Some(Sizes {
                alloc: 4096,
                logical: 1 << 30
            })
        );

        let mut continuation = RecordBuilder::new(1024, 32)
            .base(31, 1)
            .non_resident_data(None, 100, 1 << 30, 1 << 30, None)
            .build();
        let fact = fact_from_record(32, &mut continuation, g).unwrap().unwrap();
        assert_eq!(fact.unnamed, None);
        assert_eq!(fact.base, Some((31, 1)));

        let mut streams = RecordBuilder::new(1024, 33)
            .file_name(5, 5, 1, "ads.txt")
            .non_resident_data(None, 0, 8192, 8000, None)
            .non_resident_data(Some("Zone"), 0, 4096, 10, None)
            .non_resident_data(Some("WofCompressedData"), 0, 12288, 12000, None)
            .build();
        let fact = fact_from_record(33, &mut streams, g).unwrap().unwrap();
        assert_eq!(
            fact.unnamed,
            Some(Sizes {
                alloc: 8192,
                logical: 8000
            })
        );
        assert_eq!(fact.named_alloc, 4096);
        assert_eq!(fact.wof_alloc, 12288);
    }

    #[test]
    fn unflagged_all_sparse_stream_uses_no_space() {
        let g = Geometry::new(1024);
        let volume = 1u64 << 40;
        // One sparse run of 0x1000 clusters, then the terminator.
        let mut record = RecordBuilder::new(1024, 8)
            .file_name(5, 5, 1, "$BadClus")
            .non_resident(
                attr::DATA,
                Some("$Bad"),
                0,
                volume,
                volume,
                None,
                &[0x02, 0x00, 0x10],
            )
            .build();
        let fact = fact_from_record(8, &mut record, g).unwrap().unwrap();
        assert_eq!(fact.named_alloc, 0);

        let mut real = RecordBuilder::new(1024, 9)
            .file_name(5, 5, 1, "stream.bin")
            .non_resident(
                attr::DATA,
                Some("s"),
                0,
                4096,
                4096,
                None,
                &[0x11, 0x01, 0x10],
            )
            .build();
        let fact = fact_from_record(9, &mut real, g).unwrap().unwrap();
        assert_eq!(fact.named_alloc, 4096);
    }

    #[test]
    fn free_records_and_bitmap_gaps_are_skipped() {
        let g = Geometry::new(1024);
        let mut chunk = Vec::new();
        chunk.extend(RecordBuilder::new(1024, 0).file_name(5, 5, 1, "a").build());
        chunk.extend(RecordBuilder::new(1024, 1).not_in_use().build());
        chunk.extend(RecordBuilder::new(1024, 2).file_name(5, 5, 1, "c").build());
        let mut torn = RecordBuilder::new(1024, 3).file_name(5, 5, 1, "d").build();
        torn[510] ^= 1;
        chunk.extend(torn);
        let mut bad = RecordBuilder::new(1024, 4).build();
        bad[0] = b'X';
        chunk.extend(bad);
        // Record 2 is free in the bitmap.
        let bitmap = [0b1111_1011u8];
        let batch = parse_chunk(&mut chunk, 0, g, &bitmap);
        assert_eq!(batch.facts.len(), 1);
        assert_eq!(batch.torn, 1);
        assert_eq!(batch.corrupt, 1);
        assert_eq!(batch.records_read, 4);
    }

    #[test]
    fn batches_round_trip_and_split_within_caps() {
        let fact = MftFact {
            frn: 77,
            seq: 3,
            names: vec![FactName {
                parent: 5,
                parent_seq: 5,
                namespace: 1,
                name: vec![0xD800, b'x' as u16],
            }],
            unnamed: Some(Sizes {
                alloc: 4096,
                logical: 10,
            }),
            ..MftFact::default()
        };
        let batch = MftFactBatch {
            facts: vec![fact.clone(); 10_000],
            corrupt: 1,
            torn: 2,
            records_read: 10_003,
        };
        let parts = batch.split_to_fit();
        assert!(parts.len() >= 3);
        let mut total = 0;
        for part in &parts {
            let decoded = MftFactBatch::decode(&part.encode().unwrap()).unwrap();
            assert_eq!(&decoded, part);
            total += decoded.facts.len();
        }
        assert_eq!(total, 10_000);
        assert!(MftFactBatch::decode(&[0xFF; 16]).is_err());
    }
}
