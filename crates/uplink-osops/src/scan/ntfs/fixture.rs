//! Builds synthetic FILE records for tests and the mutation harness.

#![forbid(unsafe_code)]

use super::attr;
use super::record::FIXUP_BLOCK;

const USA_OFFSET: usize = 0x30;
const USN: u16 = 0x0102;

/// A record under construction. Defaults: in use, sequence 1, no
/// attributes.
#[derive(Debug, Clone)]
pub struct RecordBuilder {
    size: usize,
    number: u64,
    sequence: u16,
    flags: u16,
    link_count: u16,
    base: u64,
    attributes: Vec<Vec<u8>>,
}

fn align8(value: usize) -> usize {
    (value + 7) & !7
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

impl RecordBuilder {
    pub fn new(size: usize, number: u64) -> Self {
        Self {
            size,
            number,
            sequence: 1,
            flags: 0x0001,
            link_count: 1,
            base: 0,
            attributes: Vec::new(),
        }
    }

    pub fn dir(mut self) -> Self {
        self.flags |= 0x0002;
        self
    }

    pub fn not_in_use(mut self) -> Self {
        self.flags &= !0x0001;
        self
    }

    pub fn sequence(mut self, sequence: u16) -> Self {
        self.sequence = sequence;
        self
    }

    /// Makes this an extension record of `record`.
    pub fn base(mut self, record: u64, sequence: u16) -> Self {
        self.base = record | (u64::from(sequence) << 48);
        self
    }

    fn resident(kind: u32, name: &[u16], value: &[u8], flags: u16) -> Vec<u8> {
        let name_offset = 0x18;
        let value_offset = align8(name_offset + name.len() * 2);
        let len = align8(value_offset + value.len());
        let mut out = vec![0u8; len];
        out[0..4].copy_from_slice(&kind.to_le_bytes());
        out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        out[8] = 0;
        out[9] = name.len() as u8;
        out[0x0A..0x0C].copy_from_slice(&(name_offset as u16).to_le_bytes());
        out[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        out[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        out[0x14..0x16].copy_from_slice(&(value_offset as u16).to_le_bytes());
        for (index, unit) in name.iter().enumerate() {
            let at = name_offset + index * 2;
            out[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out[value_offset..value_offset + value.len()].copy_from_slice(value);
        out
    }

    pub fn standard_info(mut self, attributes: u32) -> Self {
        let mut value = vec![0u8; 0x48];
        value[0x20..0x24].copy_from_slice(&attributes.to_le_bytes());
        self.attributes
            .push(Self::resident(attr::STANDARD_INFORMATION, &[], &value, 0));
        self
    }

    pub fn file_name(self, parent: u64, parent_seq: u16, namespace: u8, name: &str) -> Self {
        self.file_name_units(parent, parent_seq, namespace, &utf16(name))
    }

    pub fn file_name_units(
        mut self,
        parent: u64,
        parent_seq: u16,
        namespace: u8,
        name: &[u16],
    ) -> Self {
        let mut value = vec![0u8; 0x42 + name.len() * 2];
        let reference = parent | (u64::from(parent_seq) << 48);
        value[0..8].copy_from_slice(&reference.to_le_bytes());
        value[0x40] = name.len() as u8;
        value[0x41] = namespace;
        for (index, unit) in name.iter().enumerate() {
            let at = 0x42 + index * 2;
            value[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        self.attributes
            .push(Self::resident(attr::FILE_NAME, &[], &value, 0));
        self
    }

    pub fn resident_data(mut self, value: &[u8]) -> Self {
        self.attributes
            .push(Self::resident(attr::DATA, &[], value, 0));
        self
    }

    pub fn named_resident_data(mut self, name: &str, value: &[u8]) -> Self {
        self.attributes
            .push(Self::resident(attr::DATA, &utf16(name), value, 0));
        self
    }

    /// A non-resident `$DATA` piece. `total_alloc` marks it sparse with
    /// that compressed total.
    pub fn non_resident_data(
        self,
        name: Option<&str>,
        start_vcn: u64,
        alloc: u64,
        logical: u64,
        total_alloc: Option<u64>,
    ) -> Self {
        self.non_resident(
            attr::DATA,
            name,
            start_vcn,
            alloc,
            logical,
            total_alloc,
            &[0x11, 0x01, 0x10],
        )
    }

    /// A non-resident attribute with an explicit run list (terminator
    /// added).
    #[allow(clippy::too_many_arguments)]
    pub fn non_resident(
        mut self,
        kind: u32,
        name: Option<&str>,
        start_vcn: u64,
        alloc: u64,
        logical: u64,
        total_alloc: Option<u64>,
        runs: &[u8],
    ) -> Self {
        let name = name.map(utf16).unwrap_or_default();
        let header = if total_alloc.is_some() { 0x48 } else { 0x40 };
        let name_offset = header;
        let runs_offset = align8(name_offset + name.len() * 2);
        let len = align8(runs_offset + runs.len() + 1);
        let mut out = vec![0u8; len];
        out[0..4].copy_from_slice(&kind.to_le_bytes());
        out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        out[8] = 1;
        out[9] = name.len() as u8;
        out[0x0A..0x0C].copy_from_slice(&(name_offset as u16).to_le_bytes());
        let flags: u16 = if total_alloc.is_some() { 0x8000 } else { 0 };
        out[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        out[0x10..0x18].copy_from_slice(&start_vcn.to_le_bytes());
        out[0x20..0x22].copy_from_slice(&(runs_offset as u16).to_le_bytes());
        out[0x28..0x30].copy_from_slice(&alloc.to_le_bytes());
        out[0x30..0x38].copy_from_slice(&logical.to_le_bytes());
        out[0x38..0x40].copy_from_slice(&logical.to_le_bytes());
        if let Some(total) = total_alloc {
            out[0x40..0x48].copy_from_slice(&total.to_le_bytes());
        }
        for (index, unit) in name.iter().enumerate() {
            let at = name_offset + index * 2;
            out[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out[runs_offset..runs_offset + runs.len()].copy_from_slice(runs);
        self.attributes.push(out);
        self
    }

    pub fn reparse(mut self, tag: u32, data: &[u8]) -> Self {
        let mut value = Vec::new();
        value.extend(tag.to_le_bytes());
        value.extend((data.len() as u16).to_le_bytes());
        value.extend([0, 0]);
        value.extend_from_slice(data);
        self.attributes
            .push(Self::resident(attr::REPARSE_POINT, &[], &value, 0));
        self
    }

    /// A full `REPARSE_DATA_BUFFER` as the attribute value.
    pub fn reparse_buffer(mut self, buffer: &[u8]) -> Self {
        self.attributes
            .push(Self::resident(attr::REPARSE_POINT, &[], buffer, 0));
        self
    }

    pub fn raw_attribute(mut self, bytes: Vec<u8>) -> Self {
        self.attributes.push(bytes);
        self
    }

    /// The record with fixups applied as on disk.
    pub fn build(&self) -> Vec<u8> {
        let mut buf = vec![0u8; self.size];
        let blocks = self.size / FIXUP_BLOCK;
        let first_attribute = align8(USA_OFFSET + (blocks + 1) * 2);
        buf[0..4].copy_from_slice(b"FILE");
        buf[4..6].copy_from_slice(&(USA_OFFSET as u16).to_le_bytes());
        buf[6..8].copy_from_slice(&((blocks + 1) as u16).to_le_bytes());
        buf[0x10..0x12].copy_from_slice(&self.sequence.to_le_bytes());
        buf[0x12..0x14].copy_from_slice(&self.link_count.to_le_bytes());
        buf[0x14..0x16].copy_from_slice(&(first_attribute as u16).to_le_bytes());
        buf[0x16..0x18].copy_from_slice(&self.flags.to_le_bytes());
        buf[0x20..0x28].copy_from_slice(&self.base.to_le_bytes());
        buf[0x2C..0x30].copy_from_slice(&(self.number as u32).to_le_bytes());
        let mut at = first_attribute;
        for attribute in &self.attributes {
            let end = (at + attribute.len()).min(self.size - 8);
            buf[at..end].copy_from_slice(&attribute[..end - at]);
            at = end;
        }
        buf[at..at + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let used = at + 8;
        buf[0x18..0x1C].copy_from_slice(&(used as u32).to_le_bytes());
        buf[0x1C..0x20].copy_from_slice(&(self.size as u32).to_le_bytes());
        buf[USA_OFFSET..USA_OFFSET + 2].copy_from_slice(&USN.to_le_bytes());
        for block in 0..blocks {
            let tail = (block + 1) * FIXUP_BLOCK - 2;
            let entry = USA_OFFSET + 2 + block * 2;
            buf[entry] = buf[tail];
            buf[entry + 1] = buf[tail + 1];
            buf[tail..tail + 2].copy_from_slice(&USN.to_le_bytes());
        }
        buf
    }
}
