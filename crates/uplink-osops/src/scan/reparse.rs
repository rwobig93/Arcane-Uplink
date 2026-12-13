//! Reparse point facts shared by the walker and the MFT source.

#![forbid(unsafe_code)]

/// Junctions and volume mount points share this tag.
pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
/// Windows Overlay Filter compression (`compact /exe`).
pub const IO_REPARSE_TAG_WOF: u32 = 0x8000_0017;

/// `IsReparseTagNameSurrogate`: symlinks, junctions and mount points name
/// another file; cloud, dedup and WOF tags do not.
pub fn is_name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// Whether a `REPARSE_DATA_BUFFER` (tag, length, reserved, then the mount
/// point buffer) targets a volume (`\??\Volume{...}`) rather than a folder.
/// Every offset is checked; malformed data answers `false`.
pub fn mount_target_is_volume(data: &[u8]) -> bool {
    let u16_at = |at: usize| {
        data.get(at..at + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    let Some(tag) = data
        .get(0..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    else {
        return false;
    };
    if tag != IO_REPARSE_TAG_MOUNT_POINT {
        return false;
    }
    let (Some(offset), Some(length)) = (u16_at(8), u16_at(10)) else {
        return false;
    };
    // The path buffer starts after the four 16-bit offset and length fields.
    let start = 16 + offset;
    let Some(raw) = data.get(start..start + length) else {
        return false;
    };
    let target: Vec<u16> = raw
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let prefix: Vec<u16> = r"\??\Volume{".encode_utf16().collect();
    target.len() >= prefix.len()
        && target[..prefix.len()]
            .iter()
            .zip(&prefix)
            .all(|(a, b)| char_lower(*a) == char_lower(*b))
}

fn char_lower(unit: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
        unit + 32
    } else {
        unit
    }
}

#[cfg(test)]
pub(crate) fn mount_point_data(target: &str) -> Vec<u8> {
    let target: Vec<u8> = target
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let mut data = Vec::new();
    data.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    data.extend(((8 + target.len() + 4) as u16).to_le_bytes());
    data.extend([0, 0]);
    data.extend(0u16.to_le_bytes());
    data.extend((target.len() as u16).to_le_bytes());
    data.extend(((target.len() + 2) as u16).to_le_bytes());
    data.extend(0u16.to_le_bytes());
    data.extend(&target);
    data.extend([0, 0]);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_targets_are_told_from_folder_targets() {
        assert!(mount_target_is_volume(&mount_point_data(
            r"\??\Volume{1b3a6c2e-0000-0000-0000-100000000000}\"
        )));
        assert!(!mount_target_is_volume(&mount_point_data(
            r"\??\C:\Users\x"
        )));
        assert!(!mount_target_is_volume(&[0x03, 0, 0, 0xA0, 0, 0]));
        let mut truncated = mount_point_data(r"\??\Volume{x}\");
        truncated.truncate(20);
        assert!(!mount_target_is_volume(&truncated));
    }

    #[test]
    fn surrogates_are_links_and_wof_is_not() {
        assert!(is_name_surrogate(IO_REPARSE_TAG_MOUNT_POINT));
        assert!(is_name_surrogate(IO_REPARSE_TAG_SYMLINK));
        assert!(!is_name_surrogate(IO_REPARSE_TAG_WOF));
    }
}
