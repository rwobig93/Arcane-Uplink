//! Pure checks on a volume's MFT layout and on whether a volume may be
//! read directly at all.

#![forbid(unsafe_code)]

use super::build::MAX_RECORDS;
use super::error::MftError;
use super::runlist::Run;
use crate::volumes::VolumeKind;

/// The `NTFS_VOLUME_DATA_BUFFER` fields the reader uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VolumeData {
    pub bytes_per_sector: u32,
    pub bytes_per_cluster: u32,
    pub bytes_per_record: u32,
    pub mft_valid_data_length: u64,
    pub mft_start_lcn: u64,
    pub total_clusters: u64,
}

/// A validated layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MftLayout {
    pub record_size: usize,
    pub sector_size: usize,
    pub cluster_size: u64,
    pub record_count: u64,
    /// Byte offset of record 0 on the volume.
    pub mft_offset: u64,
}

impl MftLayout {
    pub fn validate(data: &VolumeData) -> Result<Self, MftError> {
        let layout = |reason: &str| MftError::Layout(reason.to_string());
        let record = data.bytes_per_record;
        let sector = data.bytes_per_sector;
        let cluster = data.bytes_per_cluster;
        if record != 1024 && record != 4096 {
            return Err(layout("record size is not 1 KiB or 4 KiB"));
        }
        if sector < 512 || !sector.is_power_of_two() || !record.is_multiple_of(sector) {
            return Err(layout("sector size does not fit the record size"));
        }
        if cluster < sector || !cluster.is_power_of_two() || cluster > 2 * 1024 * 1024 {
            return Err(layout("cluster size is out of range"));
        }
        if data.mft_valid_data_length == 0
            || !data.mft_valid_data_length.is_multiple_of(u64::from(record))
        {
            return Err(layout("table length is not a whole number of records"));
        }
        let record_count = data.mft_valid_data_length / u64::from(record);
        if record_count > MAX_RECORDS {
            return Err(layout("too many records"));
        }
        if data.total_clusters != 0 && data.mft_start_lcn >= data.total_clusters {
            return Err(layout("table start is outside the volume"));
        }
        let mft_offset = data
            .mft_start_lcn
            .checked_mul(u64::from(cluster))
            .ok_or_else(|| layout("table start overflows"))?;
        Ok(Self {
            record_size: record as usize,
            sector_size: sector as usize,
            cluster_size: u64::from(cluster),
            record_count,
            mft_offset,
        })
    }
}

/// A contiguous byte range of the MFT on the volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// Byte offset on the volume.
    pub offset: u64,
    pub len: u64,
    /// Number of the first record in this extent.
    pub first_record: u64,
}

/// Maps `$MFT`'s data runs to byte extents covering exactly
/// `layout.record_count` records. Sparse runs, gaps or short coverage are
/// layout errors.
pub fn extents_from_runs(
    runs: &[Run],
    layout: &MftLayout,
    total_clusters: u64,
) -> Result<Vec<Extent>, MftError> {
    let wanted = layout.record_count * layout.record_size as u64;
    let mut extents = Vec::new();
    let mut covered = 0u64;
    let mut expected_vcn = 0u64;
    for run in runs {
        if run.vcn != expected_vcn {
            return Err(MftError::Layout("table pieces are not contiguous".into()));
        }
        expected_vcn = run.vcn + run.clusters;
        if covered >= wanted {
            break;
        }
        let Some(lcn) = run.lcn else {
            return Err(MftError::Layout("table has a sparse piece".into()));
        };
        if total_clusters != 0 && lcn.saturating_add(run.clusters) > total_clusters {
            return Err(MftError::Layout("table piece is outside the volume".into()));
        }
        let len = run
            .clusters
            .checked_mul(layout.cluster_size)
            .ok_or_else(|| MftError::Layout("table piece overflows".into()))?
            .min(wanted - covered);
        if !len.is_multiple_of(layout.record_size as u64) {
            return Err(MftError::Layout("table piece splits a record".into()));
        }
        extents.push(Extent {
            offset: lcn * layout.cluster_size,
            len,
            first_record: covered / layout.record_size as u64,
        });
        covered += len;
    }
    if covered < wanted {
        return Err(MftError::Layout(
            "table pieces do not cover its length".into(),
        ));
    }
    Ok(extents)
}

/// What decides whether a volume may be read directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeFacts {
    pub fs_type: String,
    pub kind: VolumeKind,
    pub usb: bool,
}

/// Only fixed, internal NTFS volumes are read directly; removable media
/// are where a crafted table is most likely and the walker serves them.
pub fn check_volume(facts: &VolumeFacts) -> Result<(), MftError> {
    if facts.fs_type != "NTFS" {
        return Err(MftError::NotNtfs);
    }
    if facts.kind != VolumeKind::Fixed {
        return Err(MftError::NotFixed);
    }
    if facts.usb {
        return Err(MftError::Usb);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> VolumeData {
        VolumeData {
            bytes_per_sector: 512,
            bytes_per_cluster: 4096,
            bytes_per_record: 1024,
            mft_valid_data_length: 1024 * 1000,
            mft_start_lcn: 786_432,
            total_clusters: 10_000_000,
        }
    }

    #[test]
    fn sane_layouts_validate() {
        let layout = MftLayout::validate(&data()).unwrap();
        assert_eq!(layout.record_count, 1000);
        assert_eq!(layout.mft_offset, 786_432 * 4096);
    }

    #[test]
    fn odd_layouts_are_refused() {
        let mut bad = data();
        bad.bytes_per_record = 2048;
        assert!(MftLayout::validate(&bad).is_err());
        let mut bad = data();
        bad.bytes_per_record = 4096;
        bad.bytes_per_sector = 8192;
        assert!(MftLayout::validate(&bad).is_err());
        let mut bad = data();
        bad.bytes_per_sector = 768;
        assert!(MftLayout::validate(&bad).is_err());
        let mut bad = data();
        bad.mft_valid_data_length = 1000;
        assert!(MftLayout::validate(&bad).is_err());
    }

    #[test]
    fn extents_must_cover_the_table() {
        let layout = MftLayout::validate(&data()).unwrap();
        // 1000 records of 1 KiB = 250 clusters of 4 KiB.
        let runs = [
            Run {
                vcn: 0,
                lcn: Some(100),
                clusters: 200,
            },
            Run {
                vcn: 200,
                lcn: Some(5000),
                clusters: 64,
            },
        ];
        let extents = extents_from_runs(&runs, &layout, 10_000_000).unwrap();
        assert_eq!(extents.len(), 2);
        assert_eq!(extents[1].first_record, 800);
        assert_eq!(extents[1].len, 200 * 1024);

        let short = [Run {
            vcn: 0,
            lcn: Some(100),
            clusters: 200,
        }];
        assert!(extents_from_runs(&short, &layout, 10_000_000).is_err());
        let sparse = [
            Run {
                vcn: 0,
                lcn: Some(100),
                clusters: 200,
            },
            Run {
                vcn: 200,
                lcn: None,
                clusters: 64,
            },
        ];
        assert!(extents_from_runs(&sparse, &layout, 10_000_000).is_err());
        let outside = [Run {
            vcn: 0,
            lcn: Some(9_999_990),
            clusters: 300,
        }];
        assert!(extents_from_runs(&outside, &layout, 10_000_000).is_err());
    }

    #[test]
    fn only_fixed_internal_ntfs_volumes_are_read() {
        let mut facts = VolumeFacts {
            fs_type: "NTFS".into(),
            kind: VolumeKind::Fixed,
            usb: false,
        };
        assert!(check_volume(&facts).is_ok());
        facts.usb = true;
        assert_eq!(check_volume(&facts), Err(MftError::Usb));
        facts.usb = false;
        facts.kind = VolumeKind::Removable;
        assert_eq!(check_volume(&facts), Err(MftError::NotFixed));
        facts.kind = VolumeKind::Fixed;
        facts.fs_type = "ReFS".into();
        assert_eq!(check_volume(&facts), Err(MftError::NotNtfs));
    }
}
