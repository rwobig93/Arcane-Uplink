//! The few attribute types the scan reads; everything else is skipped by
//! its length.

#![forbid(unsafe_code)]

use super::error::RecordError;
use super::record::{u16_at, u32_at, u64_at, FileReference, RawAttribute};

pub const STANDARD_INFORMATION: u32 = 0x10;
pub const ATTRIBUTE_LIST: u32 = 0x20;
pub const FILE_NAME: u32 = 0x30;
pub const DATA: u32 = 0x80;
pub const BITMAP: u32 = 0xB0;
pub const REPARSE_POINT: u32 = 0xC0;

const FLAG_COMPRESSED: u16 = 0x0001;
const FLAG_SPARSE: u16 = 0x8000;

/// File name namespaces.
pub const NAMESPACE_POSIX: u8 = 0;
pub const NAMESPACE_WIN32: u8 = 1;
pub const NAMESPACE_DOS: u8 = 2;
pub const NAMESPACE_WIN32_AND_DOS: u8 = 3;

/// The longest name NTFS stores.
pub const MAX_NAME_UNITS: usize = 255;

/// `$STANDARD_INFORMATION` file attributes.
pub fn standard_information(attribute: &RawAttribute<'_>) -> Result<u32, RecordError> {
    let value = attribute.resident_value()?;
    u32_at(value, 0x20).ok_or(RecordError::BadAttribute)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileNameAttr {
    pub parent: FileReference,
    pub namespace: u8,
    pub name: Vec<u16>,
}

pub fn file_name(attribute: &RawAttribute<'_>) -> Result<FileNameAttr, RecordError> {
    let value = attribute.resident_value()?;
    let parent = FileReference::from_raw(u64_at(value, 0).ok_or(RecordError::BadAttribute)?);
    let len = usize::from(*value.get(0x40).ok_or(RecordError::BadAttribute)?);
    let namespace = *value.get(0x41).ok_or(RecordError::BadAttribute)?;
    if namespace > NAMESPACE_WIN32_AND_DOS || len == 0 || len > MAX_NAME_UNITS {
        return Err(RecordError::BadAttribute);
    }
    let raw = value
        .get(0x42..0x42 + len * 2)
        .ok_or(RecordError::BadAttribute)?;
    Ok(FileNameAttr {
        parent,
        namespace,
        name: raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect(),
    })
}

/// Sizes of one `$DATA` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamSizes {
    /// Bytes on disk: the compressed total for compressed or sparse
    /// streams, 0 for resident data.
    pub alloc: u64,
    pub logical: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataSizes {
    Known(StreamSizes),
    /// A later piece of a fragmented stream; sizes come from the piece
    /// that starts at VCN 0.
    Continuation,
}

pub fn data_sizes(attribute: &RawAttribute<'_>) -> Result<DataSizes, RecordError> {
    if !attribute.non_resident {
        let value = attribute.resident_value()?;
        return Ok(DataSizes::Known(StreamSizes {
            alloc: 0,
            logical: value.len() as u64,
        }));
    }
    let bytes = attribute.bytes;
    let start_vcn = u64_at(bytes, 0x10).ok_or(RecordError::BadAttribute)?;
    if start_vcn != 0 {
        return Ok(DataSizes::Continuation);
    }
    let allocated = u64_at(bytes, 0x28).ok_or(RecordError::BadAttribute)?;
    let logical = u64_at(bytes, 0x30).ok_or(RecordError::BadAttribute)?;
    let packed = attribute.flags & (FLAG_COMPRESSED | FLAG_SPARSE) != 0;
    let alloc = if packed {
        u64_at(bytes, 0x40).ok_or(RecordError::BadAttribute)?
    } else if all_runs_sparse(attribute) {
        // `$BadClus:$Bad` is one sparse run across the volume without the
        // sparse flag, so 0x28 would claim the whole volume.
        0
    } else {
        allocated
    };
    Ok(DataSizes::Known(StreamSizes { alloc, logical }))
}

/// True when the attribute's run list is non-empty and holds only sparse
/// runs; an unreadable list counts as not sparse.
fn all_runs_sparse(attribute: &RawAttribute<'_>) -> bool {
    let Ok(bytes) = run_list(attribute) else {
        return false;
    };
    match super::runlist::decode(bytes, 0) {
        Ok(runs) => !runs.is_empty() && runs.iter().all(|run| run.lcn.is_none()),
        Err(_) => false,
    }
}

/// Offset and bytes of a non-resident attribute's run list.
pub fn run_list<'a>(attribute: &RawAttribute<'a>) -> Result<&'a [u8], RecordError> {
    if !attribute.non_resident {
        return Err(RecordError::BadAttribute);
    }
    let offset = usize::from(u16_at(attribute.bytes, 0x20).ok_or(RecordError::BadAttribute)?);
    attribute
        .bytes
        .get(offset..)
        .ok_or(RecordError::BadAttribute)
}

/// Starting VCN of a non-resident attribute.
pub fn start_vcn(attribute: &RawAttribute<'_>) -> Result<u64, RecordError> {
    u64_at(attribute.bytes, 0x10).ok_or(RecordError::BadAttribute)
}

/// Logical size of a non-resident attribute.
pub fn data_size(attribute: &RawAttribute<'_>) -> Result<u64, RecordError> {
    u64_at(attribute.bytes, 0x30).ok_or(RecordError::BadAttribute)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReparseAttr {
    pub tag: u32,
    /// A mount point whose target is a volume rather than a folder.
    pub volume_mount: bool,
}

/// The reparse tag; non-resident reparse data (very large custom points)
/// is not read and reports tag 0.
pub fn reparse_point(attribute: &RawAttribute<'_>) -> Result<ReparseAttr, RecordError> {
    if attribute.non_resident {
        return Ok(ReparseAttr {
            tag: 0,
            volume_mount: false,
        });
    }
    let value = attribute.resident_value()?;
    let tag = u32_at(value, 0).ok_or(RecordError::BadAttribute)?;
    Ok(ReparseAttr {
        tag,
        volume_mount: crate::scan::reparse::mount_target_is_volume(value),
    })
}
