//! [`PackageIdentity`]: a path- and version-independent handle for one
//! installed product, stored as a string in `PackageRecord::extra["identity"]`.
//!
//! [`PackageKey`](uplink_proto::installs::PackageKey) stays the storage key;
//! identity is a correlation layer on top of it. Two records with different
//! keys but the same identity are the same product before and after an
//! update (a DisplayName that embeds the version, a new MSI ProductCode, a
//! Debian kernel ABI bump), which is how [`super::InventoryDiff`] turns a
//! remove plus install pair into one update.

use uplink_proto::installs::{InstallScope, PackageRecord, PackageSourceKind};

/// Key of [`PackageRecord::extra`] holding the identity string.
pub const IDENTITY_KEY: &str = "identity";
/// Key of [`PackageRecord::extra`] holding an MSI product's `UpgradeCode`.
pub const MSI_UPGRADE_CODE_KEY: &str = "msi_upgrade_code";

/// Stable product identity, rendered by [`Self::identity_string`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PackageIdentity {
    /// MSIX package family name (`msix:`).
    Msix(String),
    /// MSI `UpgradeCode`, shared by every ProductCode of one product line
    /// (`msiu:`).
    MsiUpgrade(String),
    /// A non-GUID uninstall key name that does not carry a version (Inno
    /// Setup `{GUID}_is1`, NSIS and Squirrel fixed names) in one registry
    /// root (`reg:`).
    RegistryKey {
        root_scope: String,
        key_name: String,
    },
    /// Display name with version and architecture tokens removed, the
    /// publisher, and the architecture kept as its own component so x86 and
    /// x64 builds stay distinct (`np2:`).
    NamePublisher {
        name: String,
        publisher: String,
        arch: String,
    },
    /// Linux package: source, package family (the name, or a normalised
    /// name for the versioned-name families in [`FAMILY_RULES`]) and
    /// architecture class (`lx:`).
    Linux {
        source: String,
        family: String,
        arch_class: String,
    },
}

impl PackageIdentity {
    /// The stored form, unique per variant thanks to its prefix.
    pub fn identity_string(&self) -> String {
        match self {
            PackageIdentity::Msix(family) => format!("msix:{family}"),
            PackageIdentity::MsiUpgrade(code) => format!("msiu:{code}"),
            PackageIdentity::RegistryKey {
                root_scope,
                key_name,
            } => format!("reg:{root_scope}:{key_name}"),
            PackageIdentity::NamePublisher {
                name,
                publisher,
                arch,
            } => format!("np2:{name}|{publisher}|{arch}"),
            PackageIdentity::Linux {
                source,
                family,
                arch_class,
            } => format!("lx:{source}:{family}:{arch_class}"),
        }
    }

    /// Derives the identity from a record's fields and `extra`. The same
    /// function runs at parse time and on stored records written before
    /// identities existed, so both sides of a diff agree. `None` for
    /// heuristic sources (AppImage) and sources without a stable handle.
    pub fn derive(record: &PackageRecord) -> Option<Self> {
        match &record.source {
            PackageSourceKind::Msix => {
                let family = record
                    .extra
                    .get("msix_family_name")
                    .map(String::as_str)
                    .or_else(|| record.key.0.strip_prefix("msix:"))?
                    .trim();
                (!family.is_empty()).then(|| PackageIdentity::Msix(family.to_lowercase()))
            }
            PackageSourceKind::WindowsRegistry => Some(Self::windows_registry(record)),
            PackageSourceKind::Dpkg
            | PackageSourceKind::Dnf
            | PackageSourceKind::Pacman
            | PackageSourceKind::Zypper
            | PackageSourceKind::Snap
            | PackageSourceKind::Flatpak
            | PackageSourceKind::RpmOstree => Some(Self::linux(
                &record.source,
                &record.name,
                record.extra.get("arch").map(String::as_str),
            )),
            _ => None,
        }
    }

    /// Stores the derived identity in `record.extra[IDENTITY_KEY]`.
    pub fn attach(record: &mut PackageRecord) {
        if let Some(identity) = Self::derive(record) {
            record
                .extra
                .insert(IDENTITY_KEY.into(), identity.identity_string());
        }
    }

    /// The record's stored identity, or one derived from its fields when it
    /// was stored without one.
    pub fn of(record: &PackageRecord) -> Option<String> {
        record
            .extra
            .get(IDENTITY_KEY)
            .cloned()
            .or_else(|| Self::derive(record).map(|identity| identity.identity_string()))
    }

    /// Linux identity: `name` goes through [`family`] for dpkg only, since
    /// the versioned-name families are Debian conventions.
    pub fn linux(source: &PackageSourceKind, name: &str, arch: Option<&str>) -> Self {
        let name = name.trim();
        let family = if *source == PackageSourceKind::Dpkg {
            family(name)
        } else {
            name.to_string()
        };
        PackageIdentity::Linux {
            source: source.label().to_string(),
            family,
            arch_class: arch_class(arch),
        }
    }

    /// Windows Uninstall entry, by precedence: MSI `UpgradeCode`, a stable
    /// non-GUID key name, then the version-free name and publisher.
    fn windows_registry(record: &PackageRecord) -> Self {
        let extra = |key: &str| record.extra.get(key).map(String::as_str);
        if extra("windows_installer") == Some("1") {
            if let Some(code) = extra(MSI_UPGRADE_CODE_KEY).and_then(normalise_guid) {
                return PackageIdentity::MsiUpgrade(code);
            }
        }
        let key_name = extra("registry_key").unwrap_or_default().trim();
        if !key_name.is_empty()
            && !is_braced_guid(key_name)
            && !carries_version(key_name, record.version.as_deref())
        {
            let root = extra("registry_root").unwrap_or_default();
            let root_scope = match (&record.scope, root) {
                (InstallScope::User { user }, "hku") => format!("hku:{user}"),
                _ => root.to_string(),
            };
            return PackageIdentity::RegistryKey {
                root_scope,
                key_name: key_name.to_lowercase(),
            };
        }
        let (name, arch) = split_display_name(&record.name);
        PackageIdentity::NamePublisher {
            name,
            publisher: record
                .publisher
                .as_deref()
                .map(collapse_lower)
                .unwrap_or_default(),
            arch,
        }
    }
}

/// One explicit normalisation of a package name whose version is part of
/// the name. Unknown names are never normalised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FamilyRule {
    /// Debian and Ubuntu kernel packages:
    /// `<prefix><upstream>[-<abi>][-<flavour>]` -> `<prefix>*[-<flavour>]`,
    /// e.g. `linux-image-6.8.0-45-generic` -> `linux-image-*-generic`.
    KernelAbi { prefix: &'static str },
    /// Debian's 64-bit `time_t` library transition: `<name><digit>t64` ->
    /// `<name><digit>` (`libssl3t64` -> `libssl3`). A pair only forms when
    /// the same change removed the unsuffixed package.
    Time64Suffix,
}

/// Longest prefixes first, so `linux-modules-extra-` wins over
/// `linux-modules-`.
pub const FAMILY_RULES: &[FamilyRule] = &[
    FamilyRule::KernelAbi {
        prefix: "linux-image-unsigned-",
    },
    FamilyRule::KernelAbi {
        prefix: "linux-modules-extra-",
    },
    FamilyRule::KernelAbi {
        prefix: "linux-headers-",
    },
    FamilyRule::KernelAbi {
        prefix: "linux-modules-",
    },
    FamilyRule::KernelAbi {
        prefix: "linux-image-",
    },
    FamilyRule::KernelAbi {
        prefix: "linux-tools-",
    },
    FamilyRule::Time64Suffix,
];

impl FamilyRule {
    /// The family for `name`, when this rule applies to it.
    pub fn apply(&self, name: &str) -> Option<String> {
        match self {
            FamilyRule::KernelAbi { prefix } => {
                let rest = name.strip_prefix(prefix)?;
                let mut parts = rest.splitn(2, '-');
                let upstream = parts.next()?;
                if !is_dotted_number(upstream) {
                    return None;
                }
                let mut tail = parts.next();
                if let Some((abi, flavour)) = tail.map(|t| t.split_once('-').unwrap_or((t, ""))) {
                    if !abi.is_empty() && abi.chars().all(|c| c.is_ascii_digit()) {
                        tail = (!flavour.is_empty()).then_some(flavour);
                    }
                }
                Some(match tail {
                    Some(flavour) => format!("{prefix}*-{flavour}"),
                    None => format!("{prefix}*"),
                })
            }
            FamilyRule::Time64Suffix => {
                let stem = name.strip_suffix("t64")?;
                stem.ends_with(|c: char| c.is_ascii_digit())
                    .then(|| stem.to_string())
            }
        }
    }
}

/// Package family under [`FAMILY_RULES`]; the name itself when no rule
/// applies.
pub fn family(name: &str) -> String {
    FAMILY_RULES
        .iter()
        .find_map(|rule| rule.apply(name))
        .unwrap_or_else(|| name.to_string())
}

/// `any`/`all`/`noarch` (and a missing arch) collapse to `all`.
pub fn arch_class(arch: Option<&str>) -> String {
    match arch.map(str::trim).filter(|a| !a.is_empty()) {
        None => "all".into(),
        Some(arch) => match arch.to_ascii_lowercase().as_str() {
            "any" | "all" | "noarch" => "all".into(),
            other => other.to_string(),
        },
    }
}

/// Splits a Windows display name into the version-free lowercase name and
/// a canonical architecture (`x64`, `x86`, `arm64`, or empty).
pub fn split_display_name(name: &str) -> (String, String) {
    let lowered = name.to_lowercase();
    let spaced: String = lowered
        .chars()
        .map(|c| match c {
            '(' | ')' | '[' | ']' | ',' => ' ',
            other => other,
        })
        .collect();
    let mut arch = String::new();
    let mut kept = Vec::new();
    for token in spaced.split_whitespace() {
        if let Some(canonical) = canonical_arch(token) {
            if arch.is_empty() {
                arch = canonical.to_string();
            }
            continue;
        }
        if is_version_token(token) || token.chars().all(|c| "-:/|".contains(c)) {
            continue;
        }
        kept.push(token);
    }
    let base = kept.join(" ");
    let base = base.trim_end_matches(['-', ':', ' ']).to_string();
    if base.is_empty() {
        (collapse_lower(name), arch)
    } else {
        (base, arch)
    }
}

fn canonical_arch(token: &str) -> Option<&'static str> {
    match token {
        "x64" | "amd64" | "x86_64" | "x86-64" | "64-bit" | "64bit" | "win64" => Some("x64"),
        "x86" | "i386" | "i686" | "32-bit" | "32bit" | "win32" => Some("x86"),
        "arm64" | "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// `1.2`, `24.08`, `v3.12.4`, `14.40.33810.0`: dotted numbers only, so a
/// year range (`2015-2022`) or a single number (`Java 8`) is kept.
fn is_version_token(token: &str) -> bool {
    is_dotted_number(token.strip_prefix('v').unwrap_or(token))
}

fn is_dotted_number(text: &str) -> bool {
    let mut groups = 0;
    for group in text.split('.') {
        if group.is_empty() || !group.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        groups += 1;
    }
    groups >= 2
}

/// Whether an uninstall key name embeds a version, so it changes with it.
/// An undotted DisplayVersion (`1`) is not searched for, since it would
/// match the digits of names like `{GUID}_is1`.
fn carries_version(key_name: &str, version: Option<&str>) -> bool {
    let key = key_name.to_lowercase();
    let embeds_display_version = version
        .map(str::trim)
        .filter(|v| v.contains('.'))
        .is_some_and(|v| key.contains(&v.to_lowercase()));
    embeds_display_version
        || key
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
            .any(|token| is_version_token(token.trim_matches('.')))
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`.
pub fn is_braced_guid(text: &str) -> bool {
    let Some(inner) = text
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    else {
        return false;
    };
    let groups: Vec<&str> = inner.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    groups.len() == lengths.len()
        && groups
            .iter()
            .zip(lengths)
            .all(|(group, len)| group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Lowercase GUID without braces, when `text` is a braced GUID.
fn normalise_guid(text: &str) -> Option<String> {
    is_braced_guid(text).then(|| {
        text.trim()
            .trim_start_matches('{')
            .trim_end_matches('}')
            .to_ascii_lowercase()
    })
}

fn collapse_lower(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::PackageKey;

    fn registry(name: &str, version: &str, key_name: &str, root: &str) -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey::name_publisher(name, Some("Acme")),
            name,
            PackageSourceKind::WindowsRegistry,
        );
        record.version = Some(version.into());
        record.publisher = Some("Acme".into());
        record.extra.insert("registry_key".into(), key_name.into());
        record.extra.insert("registry_root".into(), root.into());
        record
    }

    fn id(record: &PackageRecord) -> String {
        PackageIdentity::of(record).unwrap()
    }

    #[test]
    fn display_names_lose_versions_but_keep_architecture() {
        assert_eq!(
            split_display_name("7-Zip 24.08 (x64)"),
            ("7-zip".into(), "x64".into())
        );
        assert_eq!(
            split_display_name("Python 3.12.4 (64-bit)"),
            ("python".into(), "x64".into())
        );
        assert_eq!(
            split_display_name(
                "Microsoft Visual C++ 2015-2022 Redistributable (x64) - 14.40.33810"
            ),
            (
                "microsoft visual c++ 2015-2022 redistributable".into(),
                "x64".into()
            )
        );
        assert_eq!(
            split_display_name("Mozilla Firefox (x64 en-US)"),
            ("mozilla firefox en-us".into(), "x64".into())
        );
        assert_eq!(
            split_display_name("Java 8 Update 401"),
            ("java 8 update 401".into(), String::new())
        );
        assert_eq!(split_display_name("1.2.3"), ("1.2.3".into(), String::new()));
    }

    #[test]
    fn x86_and_x64_redistributables_stay_distinct() {
        let x64 = registry(
            "Microsoft Visual C++ 2015-2022 Redistributable (x64) - 14.40.33810",
            "14.40.33810.0",
            "{11111111-1111-1111-1111-111111111111}",
            "hklm",
        );
        let x86 = registry(
            "Microsoft Visual C++ 2015-2022 Redistributable (x86) - 14.40.33810",
            "14.40.33810.0",
            "{22222222-2222-2222-2222-222222222222}",
            "hklm_wow6432",
        );
        assert_ne!(id(&x64), id(&x86));
        assert!(id(&x64).ends_with("|x64"));
    }

    #[test]
    fn stable_key_names_win_over_display_names() {
        let old = registry("7-Zip 23.01 (x64)", "23.01", "7-Zip", "hklm");
        let new = registry("7-Zip 24.08 (x64)", "24.08", "7-Zip", "hklm");
        assert_eq!(id(&old), "reg:hklm:7-zip");
        assert_eq!(id(&old), id(&new));

        let inno = registry(
            "Git",
            "2.47.0",
            "{F3B5F0E1-2E68-4A60-8E70-3AB1C4D6D7B0}_is1",
            "hklm",
        );
        assert!(id(&inno).starts_with("reg:hklm:{f3b5f0e1"));
    }

    #[test]
    fn versioned_or_guid_key_names_fall_back_to_name_and_publisher() {
        let firefox = registry(
            "Mozilla Firefox (x64 en-US)",
            "120.0",
            "Mozilla Firefox 120.0 (x64 en-US)",
            "hklm",
        );
        assert_eq!(id(&firefox), "np2:mozilla firefox en-us|acme|x64");
        let dotted_key = registry("Tool", "5", "Tool 4.1", "hklm");
        assert!(id(&dotted_key).starts_with("np2:"));
        let guid = registry(
            "Exe Guid App 1.0",
            "1.0",
            "{33333333-3333-3333-3333-333333333333}",
            "hklm",
        );
        assert_eq!(id(&guid), "np2:exe guid app|acme|");
    }

    #[test]
    fn other_user_registry_keys_are_scoped_by_sid() {
        let mut record = registry("Tool", "1", "Tool", "hku");
        record.scope = InstallScope::User {
            user: "S-1-5-21-1".into(),
        };
        assert_eq!(id(&record), "reg:hku:S-1-5-21-1:tool");
    }

    #[test]
    fn msi_upgrade_code_is_preferred_when_known() {
        let mut record = registry(
            "Msi App",
            "2.0",
            "{44444444-4444-4444-4444-444444444444}",
            "hklm",
        );
        record.extra.insert("windows_installer".into(), "1".into());
        assert!(id(&record).starts_with("np2:"));
        record.extra.insert(
            MSI_UPGRADE_CODE_KEY.into(),
            "{81D2FB60-16BA-21F2-50A0-1DB2F941C196}".into(),
        );
        assert_eq!(id(&record), "msiu:81d2fb60-16ba-21f2-50a0-1db2f941c196");
    }

    #[test]
    fn msix_identity_is_the_family_name() {
        let mut record = PackageRecord::new(
            PackageKey::source_name(&PackageSourceKind::Msix, "Contoso.App_8wekyb3d8bbwe"),
            "Contoso.App",
            PackageSourceKind::Msix,
        );
        assert_eq!(id(&record), "msix:contoso.app_8wekyb3d8bbwe");
        record
            .extra
            .insert("msix_family_name".into(), "Contoso.Other_x".into());
        assert_eq!(id(&record), "msix:contoso.other_x");
    }

    #[test]
    fn stored_identity_wins_and_attach_stores_the_derived_one() {
        let mut record = registry("Tool", "1", "Tool", "hklm");
        PackageIdentity::attach(&mut record);
        assert_eq!(record.extra[IDENTITY_KEY], "reg:hklm:tool");
        record
            .extra
            .insert(IDENTITY_KEY.into(), "reg:hklm:other".into());
        assert_eq!(id(&record), "reg:hklm:other");

        let mut appimage = PackageRecord::new(
            PackageKey("appimage:x".into()),
            "x",
            PackageSourceKind::AppImage,
        );
        PackageIdentity::attach(&mut appimage);
        assert!(PackageIdentity::of(&appimage).is_none());
    }

    #[test]
    fn kernel_packages_collapse_to_one_family_per_flavour() {
        for (name, expected) in [
            ("linux-image-6.8.0-45-generic", "linux-image-*-generic"),
            ("linux-image-6.8.0-50-generic", "linux-image-*-generic"),
            ("linux-headers-6.8.0-45-generic", "linux-headers-*-generic"),
            ("linux-headers-6.8.0-45", "linux-headers-*"),
            (
                "linux-modules-extra-6.8.0-45-generic",
                "linux-modules-extra-*-generic",
            ),
            (
                "linux-modules-6.8.0-45-lowlatency",
                "linux-modules-*-lowlatency",
            ),
            ("linux-tools-6.8.0-45-generic", "linux-tools-*-generic"),
            (
                "linux-image-unsigned-6.8.0-45-generic",
                "linux-image-unsigned-*-generic",
            ),
            ("linux-image-6.1.0-18-amd64", "linux-image-*-amd64"),
            (
                "linux-image-6.1.0-18-cloud-amd64",
                "linux-image-*-cloud-amd64",
            ),
            ("linux-image-6.12.9-amd64", "linux-image-*-amd64"),
            ("linux-headers-6.1.0-18-common", "linux-headers-*-common"),
        ] {
            assert_eq!(family(name), expected, "{name}");
        }
    }

    #[test]
    fn unknown_and_metapackage_names_are_never_normalised() {
        for name in [
            "linux-image-generic",
            "linux-tools-common",
            "linux-firmware",
            "kernel-core",
            "libc6",
            "curl",
            "ft64",
            "libt64",
        ] {
            assert_eq!(family(name), name);
        }
    }

    #[test]
    fn time64_libraries_join_their_unsuffixed_family() {
        assert_eq!(family("libssl3t64"), "libssl3");
        assert_eq!(family("libglib2.0-0t64"), "libglib2.0-0");
    }

    #[test]
    fn linux_identity_includes_source_family_and_arch_class() {
        let dpkg = PackageIdentity::linux(
            &PackageSourceKind::Dpkg,
            "linux-image-6.8.0-45-generic",
            Some("amd64"),
        );
        assert_eq!(
            dpkg.identity_string(),
            "lx:dpkg:linux-image-*-generic:amd64"
        );
        let rpm = PackageIdentity::linux(&PackageSourceKind::Dnf, "kernel-core", Some("noarch"));
        assert_eq!(rpm.identity_string(), "lx:dnf:kernel-core:all");
        // Family rules are Debian conventions only.
        let pacman = PackageIdentity::linux(&PackageSourceKind::Pacman, "libfoo1t64", None);
        assert_eq!(pacman.identity_string(), "lx:pacman:libfoo1t64:all");
        assert_eq!(arch_class(Some("ANY")), "all");
        assert_eq!(arch_class(Some("i386")), "i386");
    }

    #[test]
    fn guid_shape_check() {
        assert!(is_braced_guid("{6C6E6F7A-0000-4C4C-9E9E-1234567890AB}"));
        assert!(!is_braced_guid("MyApp_is1"));
        assert!(!is_braced_guid("{not-a-guid}"));
    }
}
