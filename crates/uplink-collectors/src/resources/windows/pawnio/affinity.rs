//! Processor topology and thread pinning. Intel `IA32_THERM_STATUS` is a
//! per-core MSR read on whichever logical processor executes the IOCTL, so
//! each read is pinned to one processor of the target core/package.

use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationProcessorCore, RelationProcessorPackage,
    GROUP_AFFINITY, LOGICAL_PROCESSOR_RELATIONSHIP,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadGroupAffinity};

use crate::error::SourceError;

/// A processor group and affinity mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessorAffinity {
    pub group: u16,
    pub mask: usize,
}

impl ProcessorAffinity {
    /// Narrows the mask to its lowest logical processor.
    pub fn first_processor(self) -> Self {
        Self {
            group: self.group,
            mask: self.mask & self.mask.wrapping_neg(),
        }
    }
}

/// Runs work pinned to a processor, restoring the previous affinity after.
pub trait CorePinner {
    fn run_pinned<R>(
        &self,
        affinity: ProcessorAffinity,
        work: impl FnOnce() -> R,
    ) -> Result<R, SourceError>;
}

/// Pins the calling thread with `SetThreadGroupAffinity`.
pub struct ThreadPinner;

impl CorePinner for ThreadPinner {
    fn run_pinned<R>(
        &self,
        affinity: ProcessorAffinity,
        work: impl FnOnce() -> R,
    ) -> Result<R, SourceError> {
        let target = GROUP_AFFINITY {
            Mask: affinity.mask,
            Group: affinity.group,
            Reserved: [0; 3],
        };
        let mut previous = GROUP_AFFINITY::default();
        // SAFETY: both GROUP_AFFINITY pointers reference live locals and the
        // handle is the calling thread's pseudo-handle.
        let pinned = unsafe {
            SetThreadGroupAffinity(GetCurrentThread(), &target, Some(&mut previous)).as_bool()
        };
        if !pinned {
            return Err(SourceError::Unavailable(format!(
                "cannot pin thread to group {} mask {:#x}: {}",
                affinity.group,
                affinity.mask,
                std::io::Error::last_os_error()
            )));
        }
        let result = work();
        // SAFETY: as above; restoring the affinity captured before pinning.
        let _ = unsafe { SetThreadGroupAffinity(GetCurrentThread(), &previous, None) };
        Ok(result)
    }
}

/// One pinning target (lowest logical processor) per physical core.
pub fn physical_cores() -> Result<Vec<ProcessorAffinity>, SourceError> {
    enumerate(RelationProcessorCore)
}

/// One pinning target (lowest logical processor) per CPU package.
pub fn packages() -> Result<Vec<ProcessorAffinity>, SourceError> {
    enumerate(RelationProcessorPackage)
}

fn enumerate(
    relation: LOGICAL_PROCESSOR_RELATIONSHIP,
) -> Result<Vec<ProcessorAffinity>, SourceError> {
    let mut len = 0u32;
    // SAFETY: size query with a null buffer; only `len` is written.
    let _ = unsafe { GetLogicalProcessorInformationEx(relation, None, &mut len) };
    if len == 0 {
        return Err(SourceError::Unavailable(
            "GetLogicalProcessorInformationEx returned no size".into(),
        ));
    }
    // u64 backing keeps the buffer 8-byte aligned for the API's struct view.
    let mut storage = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `storage` holds at least `len` bytes, as reported above.
    unsafe {
        GetLogicalProcessorInformationEx(relation, Some(storage.as_mut_ptr().cast()), &mut len)
    }
    .map_err(|err| SourceError::Unavailable(err.to_string()))?;
    // SAFETY: reinterpreting initialised u64 storage as bytes, within bounds.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            storage.as_ptr().cast::<u8>(),
            (len as usize).min(storage.len() * 8),
        )
    };
    Ok(parse_processor_entries(bytes))
}

/// Parses packed `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` entries of a
/// processor relationship (core/package), taking the first group mask of
/// each entry narrowed to one logical processor.
///
/// Layout (x64): `Relationship: i32 @0`, `Size: u32 @4`,
/// `PROCESSOR_RELATIONSHIP { Flags @8, EfficiencyClass @9, Reserved[20],
/// GroupCount: u16 @30, GroupMask[0] { Mask: usize @32, Group: u16 @40 } }`.
pub fn parse_processor_entries(bytes: &[u8]) -> Vec<ProcessorAffinity> {
    const MIN_ENTRY: usize = 48;
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + MIN_ENTRY <= bytes.len() {
        let entry = &bytes[offset..];
        let size = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]) as usize;
        if size < MIN_ENTRY || offset + size > bytes.len() {
            break;
        }
        let group_count = u16::from_le_bytes([entry[30], entry[31]]);
        let mut mask = [0u8; 8];
        mask.copy_from_slice(&entry[32..40]);
        let affinity = ProcessorAffinity {
            group: u16::from_le_bytes([entry[40], entry[41]]),
            mask: u64::from_le_bytes(mask) as usize,
        };
        if group_count > 0 && affinity.mask != 0 {
            out.push(affinity.first_processor());
        }
        offset += size;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core_entry(group: u16, mask: u64) -> Vec<u8> {
        let mut entry = vec![0u8; 48];
        entry[..4].copy_from_slice(&0i32.to_le_bytes());
        entry[4..8].copy_from_slice(&48u32.to_le_bytes());
        entry[30..32].copy_from_slice(&1u16.to_le_bytes());
        entry[32..40].copy_from_slice(&mask.to_le_bytes());
        entry[40..42].copy_from_slice(&group.to_le_bytes());
        entry
    }

    #[test]
    fn parses_hyperthreaded_cores_to_first_logical_processor() {
        let mut bytes = core_entry(0, 0b0011);
        bytes.extend(core_entry(0, 0b1100));
        bytes.extend(core_entry(1, 0b0110));
        assert_eq!(
            parse_processor_entries(&bytes),
            vec![
                ProcessorAffinity {
                    group: 0,
                    mask: 0b0001
                },
                ProcessorAffinity {
                    group: 0,
                    mask: 0b0100
                },
                ProcessorAffinity {
                    group: 1,
                    mask: 0b0010
                },
            ]
        );
    }

    #[test]
    fn stops_on_truncated_or_malformed_entries() {
        let mut bytes = core_entry(0, 1);
        bytes.extend_from_slice(&[0u8; 20]);
        assert_eq!(parse_processor_entries(&bytes).len(), 1);
        let mut bad = core_entry(0, 1);
        bad[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert!(parse_processor_entries(&bad).is_empty());
    }
}
