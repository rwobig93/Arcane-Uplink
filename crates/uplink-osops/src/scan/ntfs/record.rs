//! FILE record parsing: signature, update sequence fixups, header and a
//! bounds-checked attribute walk.

#![forbid(unsafe_code)]

use super::error::RecordError;

/// The update sequence protects every 512-byte block of a record,
/// whatever the device sector size.
pub const FIXUP_BLOCK: usize = 512;

/// At most this many attributes are walked in one record.
pub const MAX_ATTRIBUTES: usize = 512;

const FLAG_IN_USE: u16 = 0x0001;
const FLAG_DIRECTORY: u16 = 0x0002;

/// Sizes of a volume's file records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub record_size: usize,
}

impl Geometry {
    pub const fn new(record_size: usize) -> Self {
        Self { record_size }
    }
}

/// A 48-bit record number with its 16-bit sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileReference {
    pub record: u64,
    pub sequence: u16,
}

impl FileReference {
    pub fn from_raw(raw: u64) -> Self {
        Self {
            record: raw & 0x0000_FFFF_FFFF_FFFF,
            sequence: (raw >> 48) as u16,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordHeader {
    pub number: u64,
    pub sequence: u16,
    pub link_count: u16,
    pub in_use: bool,
    pub is_dir: bool,
    /// Set on extension records: the base record they belong to.
    pub base: Option<FileReference>,
    pub first_attribute: usize,
    pub used: usize,
}

/// A parsed record whose fixups have been applied.
#[derive(Debug)]
pub struct FileRecord<'a> {
    pub header: RecordHeader,
    buf: &'a [u8],
}

pub(crate) fn u16_at(buf: &[u8], at: usize) -> Option<u16> {
    let bytes = buf.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

pub(crate) fn u32_at(buf: &[u8], at: usize) -> Option<u32> {
    let bytes = buf.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(crate) fn u64_at(buf: &[u8], at: usize) -> Option<u64> {
    let bytes = buf.get(at..at.checked_add(8)?)?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    Some(u64::from_le_bytes(raw))
}

impl<'a> FileRecord<'a> {
    /// Checks and fixes up record `number` in place, then reads its header.
    /// `buf` must be exactly one record.
    pub fn parse(
        number: u64,
        buf: &'a mut [u8],
        geometry: Geometry,
    ) -> Result<FileRecord<'a>, RecordError> {
        if buf.len() != geometry.record_size || buf.len() < FIXUP_BLOCK {
            return Err(RecordError::Truncated);
        }
        if buf.get(0..4) != Some(b"FILE".as_slice()) {
            return Err(RecordError::BadSignature);
        }
        apply_fixups(buf)?;
        let buf: &'a [u8] = buf;
        let header = Self::header(number, buf)?;
        Ok(FileRecord { header, buf })
    }

    fn header(number: u64, buf: &[u8]) -> Result<RecordHeader, RecordError> {
        let bad = RecordError::BadHeader;
        let sequence = u16_at(buf, 0x10).ok_or(bad)?;
        let link_count = u16_at(buf, 0x12).ok_or(bad)?;
        let first_attribute = usize::from(u16_at(buf, 0x14).ok_or(bad)?);
        let flags = u16_at(buf, 0x16).ok_or(bad)?;
        let used = u32_at(buf, 0x18).ok_or(bad)? as usize;
        let allocated = u32_at(buf, 0x1C).ok_or(bad)? as usize;
        let base = u64_at(buf, 0x20).ok_or(bad)?;
        if used > allocated || allocated > buf.len() {
            return Err(bad);
        }
        if first_attribute < 0x30 || !first_attribute.is_multiple_of(8) || first_attribute >= used {
            return Err(bad);
        }
        Ok(RecordHeader {
            number,
            sequence,
            link_count,
            in_use: flags & FLAG_IN_USE != 0,
            is_dir: flags & FLAG_DIRECTORY != 0,
            base: (base != 0).then(|| FileReference::from_raw(base)),
            first_attribute,
            used,
        })
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.buf
    }

    /// The attributes in order, each bounds-checked before use.
    pub fn attributes(&self) -> AttributeIter<'a> {
        AttributeIter {
            buf: self.buf,
            offset: self.header.first_attribute,
            end: self.header.used,
            count: 0,
            done: false,
        }
    }
}

/// Verifies the update sequence and restores each block's last two bytes.
fn apply_fixups(buf: &mut [u8]) -> Result<(), RecordError> {
    let offset = usize::from(u16_at(buf, 0x04).ok_or(RecordError::BadUpdateSequence)?);
    let count = usize::from(u16_at(buf, 0x06).ok_or(RecordError::BadUpdateSequence)?);
    let blocks = buf.len() / FIXUP_BLOCK;
    if count != blocks + 1 || !offset.is_multiple_of(2) || offset < 0x28 {
        return Err(RecordError::BadUpdateSequence);
    }
    let array_end = offset
        .checked_add(count * 2)
        .ok_or(RecordError::BadUpdateSequence)?;
    if array_end > FIXUP_BLOCK - 2 {
        return Err(RecordError::BadUpdateSequence);
    }
    let usn = [buf[offset], buf[offset + 1]];
    for block in 0..blocks {
        let tail = (block + 1) * FIXUP_BLOCK - 2;
        if buf[tail..tail + 2] != usn {
            return Err(RecordError::Torn);
        }
        let entry = offset + 2 + block * 2;
        buf[tail] = buf[entry];
        buf[tail + 1] = buf[entry + 1];
    }
    Ok(())
}

/// One attribute's common header and its bytes.
#[derive(Debug, Clone, Copy)]
pub struct RawAttribute<'a> {
    pub kind: u32,
    pub non_resident: bool,
    pub flags: u16,
    /// The attribute's whole bytes (header included).
    pub bytes: &'a [u8],
    name_offset: usize,
    name_len: usize,
}

impl<'a> RawAttribute<'a> {
    /// The attribute name in UTF-16 units (empty for unnamed).
    pub fn name(&self) -> Result<Vec<u16>, RecordError> {
        let end = self.name_offset + self.name_len * 2;
        let raw = self
            .bytes
            .get(self.name_offset..end)
            .ok_or(RecordError::BadAttribute)?;
        Ok(raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect())
    }

    pub fn has_name(&self) -> bool {
        self.name_len > 0
    }

    /// The value of a resident attribute.
    pub fn resident_value(&self) -> Result<&'a [u8], RecordError> {
        if self.non_resident {
            return Err(RecordError::BadAttribute);
        }
        let len = u32_at(self.bytes, 0x10).ok_or(RecordError::BadAttribute)? as usize;
        let offset = usize::from(u16_at(self.bytes, 0x14).ok_or(RecordError::BadAttribute)?);
        let end = offset.checked_add(len).ok_or(RecordError::BadAttribute)?;
        self.bytes.get(offset..end).ok_or(RecordError::BadAttribute)
    }
}

pub struct AttributeIter<'a> {
    buf: &'a [u8],
    offset: usize,
    end: usize,
    count: usize,
    done: bool,
}

impl<'a> Iterator for AttributeIter<'a> {
    type Item = Result<RawAttribute<'a>, RecordError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let result = self.step();
        match result {
            Ok(Some(attribute)) => Some(Ok(attribute)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(error) => {
                self.done = true;
                Some(Err(error))
            }
        }
    }
}

impl<'a> AttributeIter<'a> {
    fn step(&mut self) -> Result<Option<RawAttribute<'a>>, RecordError> {
        let kind = u32_at(self.buf, self.offset).ok_or(RecordError::BadAttribute)?;
        if kind == 0xFFFF_FFFF {
            return Ok(None);
        }
        if self.offset + 4 > self.end {
            return Err(RecordError::BadAttribute);
        }
        self.count += 1;
        if self.count > MAX_ATTRIBUTES {
            return Err(RecordError::TooManyAttributes);
        }
        let len = u32_at(self.buf, self.offset + 4).ok_or(RecordError::BadAttribute)? as usize;
        if len < 0x18 || !len.is_multiple_of(8) {
            return Err(RecordError::BadAttribute);
        }
        let end = self
            .offset
            .checked_add(len)
            .ok_or(RecordError::BadAttribute)?;
        if end > self.end {
            return Err(RecordError::BadAttribute);
        }
        let bytes = &self.buf[self.offset..end];
        let non_resident = bytes[8] != 0;
        let name_len = usize::from(bytes[9]);
        let name_offset = usize::from(u16_at(bytes, 0x0A).ok_or(RecordError::BadAttribute)?);
        let flags = u16_at(bytes, 0x0C).ok_or(RecordError::BadAttribute)?;
        if name_len > 0 && name_offset + name_len * 2 > len {
            return Err(RecordError::BadAttribute);
        }
        if non_resident && len < 0x40 {
            return Err(RecordError::BadAttribute);
        }
        self.offset = end;
        Ok(Some(RawAttribute {
            kind,
            non_resident,
            flags,
            bytes,
            name_offset,
            name_len,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::RecordBuilder;
    use super::*;

    #[test]
    fn valid_records_of_both_sizes_parse() {
        for size in [1024, 4096] {
            let mut bytes = RecordBuilder::new(size, 42)
                .file_name(5, 5, 1, "hello.txt")
                .resident_data(b"hi")
                .build();
            let record = FileRecord::parse(42, &mut bytes, Geometry::new(size)).unwrap();
            assert!(record.header.in_use);
            assert!(!record.header.is_dir);
            assert_eq!(record.header.sequence, 1);
            assert_eq!(record.attributes().count(), 2);
        }
    }

    #[test]
    fn a_torn_block_is_reported() {
        let mut bytes = RecordBuilder::new(1024, 7).build();
        bytes[1022] ^= 0xFF;
        assert_eq!(
            FileRecord::parse(7, &mut bytes, Geometry::new(1024)).unwrap_err(),
            RecordError::Torn
        );
    }

    #[test]
    fn baad_and_other_signatures_are_rejected() {
        let mut bytes = RecordBuilder::new(1024, 7).build();
        bytes[0..4].copy_from_slice(b"BAAD");
        assert_eq!(
            FileRecord::parse(7, &mut bytes, Geometry::new(1024)).unwrap_err(),
            RecordError::BadSignature
        );
    }

    #[test]
    fn malformed_layouts_are_typed_errors() {
        // Attribute length running past the record.
        let mut bytes = RecordBuilder::new(1024, 1).file_name(5, 5, 1, "a").build();
        let first = usize::from(u16_at(&bytes, 0x14).unwrap());
        bytes[first + 4..first + 8].copy_from_slice(&4096u32.to_le_bytes());
        let record = FileRecord::parse(1, &mut bytes, Geometry::new(1024)).unwrap();
        assert_eq!(
            record.attributes().next().unwrap().unwrap_err(),
            RecordError::BadAttribute
        );

        // Zero attribute length.
        let mut bytes = RecordBuilder::new(1024, 1).file_name(5, 5, 1, "a").build();
        bytes[first + 4..first + 8].copy_from_slice(&0u32.to_le_bytes());
        let record = FileRecord::parse(1, &mut bytes, Geometry::new(1024)).unwrap();
        assert!(record.attributes().next().unwrap().is_err());

        // First attribute offset past the used size.
        let mut bytes = RecordBuilder::new(1024, 1).build();
        bytes[0x14..0x16].copy_from_slice(&1000u16.to_le_bytes());
        assert_eq!(
            FileRecord::parse(1, &mut bytes, Geometry::new(1024)).unwrap_err(),
            RecordError::BadHeader
        );

        // Update sequence count larger than the blocks.
        let mut bytes = RecordBuilder::new(1024, 1).build();
        bytes[0x06..0x08].copy_from_slice(&9u16.to_le_bytes());
        assert_eq!(
            FileRecord::parse(1, &mut bytes, Geometry::new(1024)).unwrap_err(),
            RecordError::BadUpdateSequence
        );

        // Wrong buffer size for the geometry.
        let mut bytes = RecordBuilder::new(1024, 1).build();
        assert_eq!(
            FileRecord::parse(1, &mut bytes, Geometry::new(4096)).unwrap_err(),
            RecordError::Truncated
        );
    }

    #[test]
    fn references_split_record_and_sequence() {
        let reference = FileReference::from_raw((7u64 << 48) | 1234);
        assert_eq!(reference.record, 1234);
        assert_eq!(reference.sequence, 7);
    }
}
