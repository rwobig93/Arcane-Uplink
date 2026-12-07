//! Static hardware facts from the raw SMBIOS table (`GetSystemFirmwareTable`
//! with the `RSMB` provider), which any user may read. Memory speed comes from
//! the Type 17 (Memory Device) structures and the system identity from Type 1.
//! A virtual machine commonly reports every speed as 0, which is `None` here,
//! never `Some(0)`.

use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, FIRMWARE_TABLE_PROVIDER};

use crate::error::SourceError;

/// `'RSMB'`.
const RSMB: FIRMWARE_TABLE_PROVIDER = FIRMWARE_TABLE_PROVIDER(0x5253_4D42);

/// `RawSMBIOSData` header: calling method, major, minor, DMI revision, u32 length.
const RAW_HEADER_LEN: usize = 8;

const TYPE_SYSTEM_INFORMATION: u8 = 1;
const TYPE_MEMORY_DEVICE: u8 = 17;
const TYPE_END_OF_TABLE: u8 = 127;

const MEMORY_SIZE_OFFSET: usize = 0x0C;
const MEMORY_SPEED_OFFSET: usize = 0x15;
const MEMORY_CONFIGURED_SPEED_OFFSET: usize = 0x20;
const MEMORY_EXTENDED_SPEED_OFFSET: usize = 0x54;
const MEMORY_EXTENDED_CONFIGURED_SPEED_OFFSET: usize = 0x58;

/// A 16-bit speed field holding this defers to the 32-bit extended field.
const SPEED_USE_EXTENDED: u16 = 0xFFFF;
/// The extended speed fields reserve the top bit.
const EXTENDED_SPEED_MASK: u32 = 0x7FFF_FFFF;

const SYSTEM_MANUFACTURER_OFFSET: usize = 0x04;
const SYSTEM_PRODUCT_OFFSET: usize = 0x05;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemIdentity {
    pub manufacturer: Option<String>,
    pub product: Option<String>,
}

struct Structure<'a> {
    kind: u8,
    formatted: &'a [u8],
    strings: Vec<&'a [u8]>,
}

impl Structure<'_> {
    fn u16_at(&self, offset: usize) -> Option<u16> {
        let bytes = self.formatted.get(offset..offset + 2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32_at(&self, offset: usize) -> Option<u32> {
        let bytes = self.formatted.get(offset..offset + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// The string a formatted-area byte indexes (1-based; 0 means none).
    fn string_at(&self, offset: usize) -> Option<String> {
        let index = usize::from(*self.formatted.get(offset)?);
        let raw = self.strings.get(index.checked_sub(1)?)?;
        let text = String::from_utf8_lossy(raw).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Speed in MT/s at a 16-bit field, deferring to its 32-bit extended
    /// companion when the field says so; `0` is unknown.
    fn speed(&self, offset: usize, extended_offset: usize) -> Option<u32> {
        let value = match self.u16_at(offset)? {
            SPEED_USE_EXTENDED => self.u32_at(extended_offset)? & EXTENDED_SPEED_MASK,
            direct => u32::from(direct),
        };
        (value != 0).then_some(value)
    }
}

pub struct SmbiosTable {
    data: Vec<u8>,
}

impl SmbiosTable {
    pub fn read() -> Result<Self, SourceError> {
        // SAFETY: a zero-length call only asks for the required size.
        let needed = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
        if needed == 0 {
            return Err(SourceError::Unavailable(
                "GetSystemFirmwareTable(RSMB) reported no SMBIOS table".into(),
            ));
        }
        let mut buffer = vec![0u8; needed as usize];
        // SAFETY: `buffer` is exactly the size the first call asked for.
        let written = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut buffer)) };
        if written == 0 || written as usize > buffer.len() {
            return Err(SourceError::Unavailable(
                "GetSystemFirmwareTable(RSMB) failed to read the SMBIOS table".into(),
            ));
        }
        buffer.truncate(written as usize);
        Self::from_bytes(&buffer)
    }

    /// Parses a raw `RSMB` buffer (8-byte header followed by the table).
    pub fn from_bytes(raw: &[u8]) -> Result<Self, SourceError> {
        let header = raw
            .get(..RAW_HEADER_LEN)
            .ok_or_else(|| SourceError::Parse("SMBIOS buffer shorter than its header".into()))?;
        let declared = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let body = &raw[RAW_HEADER_LEN..];
        let body = &body[..declared.min(body.len())];
        Ok(Self {
            data: body.to_vec(),
        })
    }

    /// Walks the structures; a truncated tail ends the walk without error.
    fn structures(&self) -> impl Iterator<Item = Structure<'_>> {
        let data = self.data.as_slice();
        let mut offset = 0usize;
        std::iter::from_fn(move || {
            let header = data.get(offset..offset + 4)?;
            let kind = header[0];
            let formatted_len = usize::from(header[1]);
            if kind == TYPE_END_OF_TABLE || formatted_len < 4 {
                return None;
            }
            let formatted = data.get(offset..offset + formatted_len)?;
            let strings_start = offset + formatted_len;
            let mut strings = Vec::new();
            let mut cursor = strings_start;
            if *data.get(cursor)? == 0 {
                // No strings: the set is a bare double NUL.
                data.get(cursor + 1)?;
                cursor += 2;
            } else {
                loop {
                    let rest = data.get(cursor..)?;
                    let end = rest.iter().position(|b| *b == 0)?;
                    if end == 0 {
                        cursor += 1;
                        break;
                    }
                    strings.push(&rest[..end]);
                    cursor += end + 1;
                }
            }
            offset = cursor;
            Some(Structure {
                kind,
                formatted,
                strings,
            })
        })
    }

    /// Highest configured memory speed across populated devices, else the
    /// highest rated speed; `None` when the firmware reports neither.
    pub fn memory_speed_mts(&self) -> Option<u32> {
        let mut configured = None;
        let mut rated = None;
        for device in self.structures().filter(|s| s.kind == TYPE_MEMORY_DEVICE) {
            // Size 0 is an empty slot.
            if device
                .u16_at(MEMORY_SIZE_OFFSET)
                .is_none_or(|size| size == 0)
            {
                continue;
            }
            configured = configured.max(device.speed(
                MEMORY_CONFIGURED_SPEED_OFFSET,
                MEMORY_EXTENDED_CONFIGURED_SPEED_OFFSET,
            ));
            rated = rated.max(device.speed(MEMORY_SPEED_OFFSET, MEMORY_EXTENDED_SPEED_OFFSET));
        }
        configured.or(rated)
    }

    #[allow(dead_code)]
    pub fn system_identity(&self) -> Option<SystemIdentity> {
        let system = self
            .structures()
            .find(|s| s.kind == TYPE_SYSTEM_INFORMATION)?;
        let identity = SystemIdentity {
            manufacturer: system.string_at(SYSTEM_MANUFACTURER_OFFSET),
            product: system.string_at(SYSTEM_PRODUCT_OFFSET),
        };
        (identity.manufacturer.is_some() || identity.product.is_some()).then_some(identity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn structure(
        kind: u8,
        formatted_len: usize,
        strings: &[&str],
        set: &[(usize, &[u8])],
    ) -> Vec<u8> {
        let mut bytes = vec![0u8; formatted_len];
        bytes[0] = kind;
        bytes[1] = formatted_len as u8;
        for (offset, value) in set {
            bytes[*offset..*offset + value.len()].copy_from_slice(value);
        }
        for s in strings {
            bytes.extend_from_slice(s.as_bytes());
            bytes.push(0);
        }
        if strings.is_empty() {
            bytes.push(0);
        }
        bytes.push(0);
        bytes
    }

    fn memory_device(size: u16, rated: u16, configured: u16) -> Vec<u8> {
        structure(
            TYPE_MEMORY_DEVICE,
            0x5C,
            &["DIMM"],
            &[
                (MEMORY_SIZE_OFFSET, &size.to_le_bytes()),
                (MEMORY_SPEED_OFFSET, &rated.to_le_bytes()),
                (MEMORY_CONFIGURED_SPEED_OFFSET, &configured.to_le_bytes()),
            ],
        )
    }

    fn raw(structures: &[Vec<u8>]) -> Vec<u8> {
        let mut body: Vec<u8> = structures.concat();
        body.extend(structure(TYPE_END_OF_TABLE, 4, &[], &[]));
        let mut raw = vec![0, 3, 3, 0];
        raw.extend((body.len() as u32).to_le_bytes());
        raw.extend(body);
        raw
    }

    fn table(structures: &[Vec<u8>]) -> SmbiosTable {
        SmbiosTable::from_bytes(&raw(structures)).unwrap()
    }

    #[test]
    fn populated_slots_report_the_highest_configured_speed_and_empty_slots_are_ignored() {
        let table = table(&[
            memory_device(16384, 3200, 2933),
            memory_device(16384, 3200, 3200),
            memory_device(0, 4800, 4800),
        ]);
        assert_eq!(table.memory_speed_mts(), Some(3200));
    }

    #[test]
    fn a_zero_configured_speed_falls_back_to_the_rated_speed() {
        let table = table(&[memory_device(8192, 2666, 0)]);
        assert_eq!(table.memory_speed_mts(), Some(2666));
    }

    #[test]
    fn all_zero_speeds_are_none() {
        let table = table(&[memory_device(8192, 0, 0)]);
        assert_eq!(table.memory_speed_mts(), None);
    }

    #[test]
    fn the_extended_field_is_used_when_the_speed_says_so() {
        let device = structure(
            TYPE_MEMORY_DEVICE,
            0x5C,
            &["DIMM"],
            &[
                (MEMORY_SIZE_OFFSET, &8192u16.to_le_bytes()),
                (MEMORY_SPEED_OFFSET, &0xFFFFu16.to_le_bytes()),
                (MEMORY_CONFIGURED_SPEED_OFFSET, &0xFFFFu16.to_le_bytes()),
                (MEMORY_EXTENDED_SPEED_OFFSET, &70_000u32.to_le_bytes()),
                (
                    MEMORY_EXTENDED_CONFIGURED_SPEED_OFFSET,
                    &(0x8000_0000u32 | 66_000).to_le_bytes(),
                ),
            ],
        );
        assert_eq!(table(&[device]).memory_speed_mts(), Some(66_000));
    }

    #[test]
    fn a_truncated_buffer_never_panics() {
        let full = raw(&[memory_device(16384, 3200, 3200)]);
        for len in 0..full.len() {
            if let Ok(table) = SmbiosTable::from_bytes(&full[..len]) {
                let _ = table.memory_speed_mts();
                let _ = table.system_identity();
            }
        }
        let cut = SmbiosTable::from_bytes(&full[..RAW_HEADER_LEN + 0x20]).unwrap();
        assert_eq!(cut.memory_speed_mts(), None);
    }

    #[test]
    fn system_identity_reads_the_type_1_strings() {
        let system = structure(
            TYPE_SYSTEM_INFORMATION,
            0x1B,
            &["Contoso", "Model X"],
            &[
                (SYSTEM_MANUFACTURER_OFFSET, &[1]),
                (SYSTEM_PRODUCT_OFFSET, &[2]),
            ],
        );
        let table = table(&[system, memory_device(8192, 3200, 3200)]);
        assert_eq!(
            table.system_identity(),
            Some(SystemIdentity {
                manufacturer: Some("Contoso".into()),
                product: Some("Model X".into()),
            })
        );
        assert_eq!(table.memory_speed_mts(), Some(3200));
    }

    #[test]
    fn a_table_without_type_1_has_no_identity() {
        assert_eq!(
            table(&[memory_device(8192, 3200, 3200)]).system_identity(),
            None
        );
    }
}
