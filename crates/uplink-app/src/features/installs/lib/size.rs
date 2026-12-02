use uplink_proto::installs::{PackageRecord, PackageSourceKind};

use crate::format::format_size_approximate;

/// Flatpak reports sizes in decimal GLib units, so a size is approximate whenever Flatpak is the
/// primary source or was merged in as an attribution.
pub fn is_approximate_size(record: &PackageRecord) -> bool {
    record.source == PackageSourceKind::Flatpak
        || record.attributions.contains(&PackageSourceKind::Flatpak)
}

/// Size cell text: a dash when unknown, never `0`; `~` prefix for approximate sizes.
pub fn size_cell(record: &PackageRecord) -> String {
    match record.size_bytes {
        None => "-".to_owned(),
        bytes => format_size_approximate(bytes, is_approximate_size(record)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::package;

    fn record(source: PackageSourceKind, attributions: Vec<PackageSourceKind>) -> PackageRecord {
        PackageRecord {
            source,
            attributions,
            ..package("pkg")
        }
    }

    #[test]
    fn flatpak_primary_is_approximate() {
        assert!(is_approximate_size(&record(
            PackageSourceKind::Flatpak,
            vec![]
        )));
    }

    #[test]
    fn flatpak_attribution_is_approximate() {
        assert!(is_approximate_size(&record(
            PackageSourceKind::Dpkg,
            vec![PackageSourceKind::Flatpak]
        )));
    }

    #[test]
    fn other_sources_are_precise() {
        assert!(!is_approximate_size(&record(
            PackageSourceKind::Winget,
            vec![]
        )));
    }

    #[test]
    fn unknown_size_is_a_dash() {
        let mut r = record(PackageSourceKind::Flatpak, vec![]);
        assert_eq!(size_cell(&r), "-");
        r.size_bytes = Some(2048);
        assert_eq!(size_cell(&r), "~2.0 KiB");
        r.source = PackageSourceKind::Winget;
        assert_eq!(size_cell(&r), "2.0 KiB");
        r.size_bytes = Some(512);
        assert_eq!(size_cell(&r), "512 B");
    }
}
