use uplink_proto::installs::PackageSourceKind;

/// Every named source kind (everything except `Other`), in display order.
pub const KNOWN_SOURCE_KINDS: [PackageSourceKind; 15] = [
    PackageSourceKind::WindowsRegistry,
    PackageSourceKind::Msi,
    PackageSourceKind::Msix,
    PackageSourceKind::Winget,
    PackageSourceKind::Chocolatey,
    PackageSourceKind::Scoop,
    PackageSourceKind::Dpkg,
    PackageSourceKind::Dnf,
    PackageSourceKind::Pacman,
    PackageSourceKind::Zypper,
    PackageSourceKind::Snap,
    PackageSourceKind::Flatpak,
    PackageSourceKind::PackageKit,
    PackageSourceKind::AppImage,
    PackageSourceKind::RpmOstree,
];

/// Human-readable label for any source kind.
pub fn source_label(source: &PackageSourceKind) -> &str {
    match source {
        PackageSourceKind::WindowsRegistry => "Windows Registry",
        PackageSourceKind::Msi => "MSI",
        PackageSourceKind::Msix => "MSIX",
        PackageSourceKind::Winget => "winget",
        PackageSourceKind::Chocolatey => "Chocolatey",
        PackageSourceKind::Scoop => "Scoop",
        PackageSourceKind::Dpkg => "dpkg/apt",
        PackageSourceKind::Dnf => "dnf",
        PackageSourceKind::Pacman => "pacman",
        PackageSourceKind::Zypper => "zypper",
        PackageSourceKind::Snap => "Snap",
        PackageSourceKind::Flatpak => "Flatpak",
        PackageSourceKind::PackageKit => "PackageKit",
        PackageSourceKind::AppImage => "AppImage",
        PackageSourceKind::RpmOstree => "rpm-ostree",
        PackageSourceKind::Other(label) => label,
    }
}

/// Stable key for de-duplication and comparison; `Other` values are namespaced.
pub fn source_key(source: &PackageSourceKind) -> String {
    match source {
        PackageSourceKind::Other(value) => format!("Other ({value})"),
        named => format!("{named:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_known_kind_has_a_non_empty_label() {
        for source in &KNOWN_SOURCE_KINDS {
            assert!(!source_label(source).is_empty());
        }
    }

    #[test]
    fn labels_every_known_variant_distinctly() {
        let labels: HashSet<_> = KNOWN_SOURCE_KINDS.iter().map(source_label).collect();
        assert_eq!(labels.len(), KNOWN_SOURCE_KINDS.len());
    }

    #[test]
    fn other_uses_its_inner_string() {
        assert_eq!(
            source_label(&PackageSourceKind::Other("custom-source".into())),
            "custom-source"
        );
    }

    #[test]
    fn keys_are_the_bare_name_for_named_variants() {
        assert_eq!(source_key(&PackageSourceKind::Flatpak), "Flatpak");
    }

    #[test]
    fn other_keys_are_namespaced_by_value() {
        let a = PackageSourceKind::Other("a".into());
        let b = PackageSourceKind::Other("b".into());
        assert_eq!(
            source_key(&PackageSourceKind::Other("custom-source".into())),
            "Other (custom-source)"
        );
        assert_ne!(source_key(&a), source_key(&b));
    }
}
