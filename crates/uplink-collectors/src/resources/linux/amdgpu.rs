//! Reads AMD GPU utilization/VRAM from
//! `/sys/class/drm/card*/device/{gpu_busy_percent,mem_info_vram_used,mem_info_vram_total}`.
//! Non-AMD cards simply lack these files, so absence is silent, not an
//! error.

use std::path::Path;

use uplink_proto::resources::GpuStats;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AmdgpuFiles {
    pub gpu_busy_percent: Option<String>,
    pub mem_info_vram_used: Option<String>,
    pub mem_info_vram_total: Option<String>,
}

/// Parses one card's already-read sysfs file contents. Split out from the
/// real directory walk ([`read_amdgpu_cards`]) so it runs as a plain unit
/// test against recorded fixture strings.
pub fn parse_amdgpu_card(index: u32, files: &AmdgpuFiles) -> Option<GpuStats> {
    let util_pct = files
        .gpu_busy_percent
        .as_deref()
        .and_then(|s| s.trim().parse::<f64>().ok());
    let memory_used_bytes = files
        .mem_info_vram_used
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok());
    let memory_total_bytes = files
        .mem_info_vram_total
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok());
    if util_pct.is_none() && memory_used_bytes.is_none() {
        // None of the amdgpu-specific files were present/parseable - this
        // card is not an amdgpu device (or the kernel driver is too old).
        return None;
    }
    Some(GpuStats {
        index,
        name: format!("amdgpu{index}"),
        util_pct,
        memory_used_bytes,
        memory_total_bytes,
        temperature_c: None,
    })
}

pub fn read_amdgpu_cards(drm_root: &Path) -> Vec<GpuStats> {
    let mut out = Vec::new();
    let Ok(cards) = std::fs::read_dir(drm_root) else {
        return out;
    };
    let mut cards: Vec<_> = cards.flatten().collect();
    cards.sort_by_key(|entry| entry.file_name());
    for (index, card) in cards.into_iter().enumerate() {
        let device_dir = card.path().join("device");
        let read = |name: &str| std::fs::read_to_string(device_dir.join(name)).ok();
        let files = AmdgpuFiles {
            gpu_busy_percent: read("gpu_busy_percent"),
            mem_info_vram_used: read("mem_info_vram_used"),
            mem_info_vram_total: read("mem_info_vram_total"),
        };
        if let Some(stats) = parse_amdgpu_card(index as u32, &files) {
            out.push(stats);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_populated_amdgpu_card() {
        let files = AmdgpuFiles {
            gpu_busy_percent: Some("37\n".into()),
            mem_info_vram_used: Some("536870912\n".into()),
            mem_info_vram_total: Some("8589934592\n".into()),
        };
        let gpu = parse_amdgpu_card(0, &files).unwrap();
        assert_eq!(gpu.util_pct, Some(37.0));
        assert_eq!(gpu.memory_used_bytes, Some(536_870_912));
        assert_eq!(gpu.memory_total_bytes, Some(8_589_934_592));
    }

    #[test]
    fn non_amdgpu_card_yields_none() {
        assert_eq!(parse_amdgpu_card(0, &AmdgpuFiles::default()), None);
    }

    #[test]
    fn missing_drm_root_yields_no_cards() {
        assert!(read_amdgpu_cards(Path::new("/does/not/exist/uplink-drm-test")).is_empty());
    }
}
