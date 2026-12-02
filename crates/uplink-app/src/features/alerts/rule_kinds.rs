//! Rule kind vocabulary: tags, labels, option lists and fresh defaults for the rule editor.

use std::fmt;

use uplink_proto::alerts::{Comparison, ExclusionField, ExclusionPattern, RuleKind, Severity};
use uplink_proto::installs::{InstallChangeKind, PackageSourceKind};
use uplink_proto::network::ActivityKind;
use uplink_proto::reachability::ReachabilityEventKind;

/// A value with the label a pick list shows for it.
#[derive(Debug, Clone, Copy)]
pub struct Choice<T: Copy> {
    pub value: T,
    pub label: &'static str,
}

impl<T: Copy> fmt::Display for Choice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label)
    }
}

impl<T: Copy + PartialEq> PartialEq for Choice<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T: Copy> Choice<T> {
    pub const fn new(value: T, label: &'static str) -> Self {
        Self { value, label }
    }
}

pub const SEVERITIES: &[Choice<Severity>] = &[
    Choice::new(Severity::Info, "Info"),
    Choice::new(Severity::Warning, "Warning"),
    Choice::new(Severity::Critical, "Critical"),
];

pub const COMPARISONS: &[Choice<Comparison>] = &[
    Choice::new(Comparison::Above, "Above"),
    Choice::new(Comparison::Below, "Below"),
];

/// The `ExclusionField` values the agent accepts per rule kind, labelled for that kind: the
/// same `Name` tag means an app name for network rules and a package name for install rules.
pub const NETWORK_EXCLUSION_FIELDS: &[Choice<ExclusionField>] = &[
    Choice::new(ExclusionField::Name, "App name"),
    Choice::new(ExclusionField::Path, "Program path"),
];

pub const INSTALL_EXCLUSION_FIELDS: &[Choice<ExclusionField>] = &[
    Choice::new(ExclusionField::Name, "Package name"),
    Choice::new(ExclusionField::Publisher, "Publisher"),
];

pub const REACHABILITY_EVENT_KINDS: [ReachabilityEventKind; 7] = [
    ReachabilityEventKind::EndpointDown,
    ReachabilityEventKind::EndpointRecovered,
    ReachabilityEventKind::HighLatency,
    ReachabilityEventKind::PacketLoss,
    ReachabilityEventKind::PathChanged,
    ReachabilityEventKind::HopFailure,
    ReachabilityEventKind::HopsSilentDestinationReachable,
];

pub const ACTIVITY_KINDS: [ActivityKind; 2] = [
    ActivityKind::NewAppConnection,
    ActivityKind::BandwidthThresholdCrossed,
];

pub const INSTALL_CHANGE_KINDS: [InstallChangeKind; 4] = [
    InstallChangeKind::Installed,
    InstallChangeKind::Updated,
    InstallChangeKind::Uninstalled,
    InstallChangeKind::Failed,
];

/// Every named package source; `Other` has no fixed entry.
pub fn named_package_sources() -> Vec<PackageSourceKind> {
    vec![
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
    ]
}

pub fn activity_kind_label(kind: ActivityKind) -> &'static str {
    match kind {
        ActivityKind::NewAppConnection => "New app connected to the network",
        ActivityKind::BandwidthThresholdCrossed => "App exceeded its bandwidth limit",
    }
}

pub fn install_kind_label(kind: InstallChangeKind) -> &'static str {
    match kind {
        InstallChangeKind::Installed => "Installed",
        InstallChangeKind::Updated => "Updated",
        InstallChangeKind::Uninstalled => "Removed",
        InstallChangeKind::Failed => "Install failed",
    }
}

pub fn package_source_name(source: &PackageSourceKind) -> String {
    let name = match source {
        PackageSourceKind::Other(label) => return label.clone(),
        PackageSourceKind::WindowsRegistry => "Windows registry",
        PackageSourceKind::Msi => "MSI",
        PackageSourceKind::Msix => "MSIX",
        PackageSourceKind::Winget => "Winget",
        PackageSourceKind::Chocolatey => "Chocolatey",
        PackageSourceKind::Scoop => "Scoop",
        PackageSourceKind::Dpkg => "dpkg",
        PackageSourceKind::Dnf => "DNF",
        PackageSourceKind::Pacman => "Pacman",
        PackageSourceKind::Zypper => "Zypper",
        PackageSourceKind::Snap => "Snap",
        PackageSourceKind::Flatpak => "Flatpak",
        PackageSourceKind::PackageKit => "PackageKit",
        PackageSourceKind::AppImage => "AppImage",
        PackageSourceKind::RpmOstree => "rpm-ostree",
    };
    name.to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKindTag {
    MetricThreshold,
    Reachability,
    NetworkActivity,
    InstallChange,
}

impl RuleKindTag {
    pub const ALL: &'static [RuleKindTag] = &[
        RuleKindTag::MetricThreshold,
        RuleKindTag::Reachability,
        RuleKindTag::NetworkActivity,
        RuleKindTag::InstallChange,
    ];

    pub fn label(self) -> &'static str {
        match self {
            RuleKindTag::MetricThreshold => "Resource limit",
            RuleKindTag::Reachability => "Target problem",
            RuleKindTag::NetworkActivity => "App network activity",
            RuleKindTag::InstallChange => "Install change",
        }
    }

    pub fn of(kind: &RuleKind) -> Self {
        match kind {
            RuleKind::MetricThreshold { .. } => RuleKindTag::MetricThreshold,
            RuleKind::Reachability { .. } => RuleKindTag::Reachability,
            RuleKind::NetworkActivity { .. } => RuleKindTag::NetworkActivity,
            RuleKind::InstallChange { .. } => RuleKindTag::InstallChange,
        }
    }
}

impl fmt::Display for RuleKindTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A fresh default payload for a rule kind, used when the kind selector switches.
pub fn default_rule_kind(tag: RuleKindTag) -> RuleKind {
    match tag {
        RuleKindTag::MetricThreshold => RuleKind::MetricThreshold {
            series: String::new(),
            comparison: Comparison::Above,
            threshold: 0.0,
            hysteresis: 0.0,
            for_ms: 0,
        },
        RuleKindTag::Reachability => RuleKind::Reachability {
            target_id: None,
            kinds: Vec::new(),
        },
        RuleKindTag::NetworkActivity => RuleKind::NetworkActivity {
            app_identity_id: None,
            kinds: Vec::new(),
            exclude: Vec::new(),
        },
        RuleKindTag::InstallChange => RuleKind::InstallChange {
            kinds: Vec::new(),
            source: None,
            exclude: Vec::new(),
        },
    }
}

/// A fresh exclusion row, defaulting to the first (always valid) field.
pub fn default_exclusion_pattern(fields: &[Choice<ExclusionField>]) -> ExclusionPattern {
    ExclusionPattern {
        field: fields[0].value,
        pattern: String::new(),
    }
}

/// Whole seconds typed by the user as milliseconds; `None` when the text is not a whole number.
pub fn ms_from_seconds_text(text: &str) -> Option<u64> {
    text.trim()
        .parse::<u64>()
        .ok()
        .map(|seconds| seconds.saturating_mul(1000))
}

pub fn seconds_from_ms(ms: u64) -> u64 {
    (ms + 500) / 1000
}

/// Adds `value` to `list`, or removes it when already present.
pub fn toggle<T: PartialEq + Clone>(list: &mut Vec<T>, value: &T) {
    match list.iter().position(|item| item == value) {
        Some(index) => {
            list.remove(index);
        }
        None => list.push(value.clone()),
    }
}

/// Whether `pattern` compiles with the same options the agent uses when it validates
/// `UpsertRule` and matches exclusions (case-insensitive).
pub fn looks_like_valid_pattern(pattern: &str) -> bool {
    regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_round_trip_through_their_default_kinds() {
        for tag in RuleKindTag::ALL {
            assert_eq!(RuleKindTag::of(&default_rule_kind(*tag)), *tag);
        }
    }

    #[test]
    fn seconds_text_converts_to_milliseconds_or_is_rejected() {
        assert_eq!(ms_from_seconds_text(" 90 "), Some(90_000));
        assert_eq!(ms_from_seconds_text("-1"), None);
        assert_eq!(ms_from_seconds_text("1.5"), None);
        assert_eq!(ms_from_seconds_text(""), None);
        assert_eq!(seconds_from_ms(1_499), 1);
        assert_eq!(seconds_from_ms(1_500), 2);
    }

    #[test]
    fn toggling_adds_then_removes() {
        let mut kinds = vec![InstallChangeKind::Installed];
        toggle(&mut kinds, &InstallChangeKind::Failed);
        assert_eq!(
            kinds,
            vec![InstallChangeKind::Installed, InstallChangeKind::Failed]
        );
        toggle(&mut kinds, &InstallChangeKind::Installed);
        assert_eq!(kinds, vec![InstallChangeKind::Failed]);
    }

    #[test]
    fn exclusions_default_to_the_first_field_of_the_kind() {
        assert_eq!(
            default_exclusion_pattern(NETWORK_EXCLUSION_FIELDS).field,
            ExclusionField::Name
        );
        assert_eq!(
            default_exclusion_pattern(INSTALL_EXCLUSION_FIELDS).field,
            ExclusionField::Name
        );
    }

    #[test]
    fn pattern_check_flags_unbalanced_groups_and_classes() {
        assert!(looks_like_valid_pattern(r"^C:\\Windows\\"));
        assert!(looks_like_valid_pattern("(a|b)[()]"));
        assert!(!looks_like_valid_pattern("(a"));
        assert!(!looks_like_valid_pattern("a)"));
        assert!(!looks_like_valid_pattern("[abc"));
        assert!(!looks_like_valid_pattern("abc\\"));
        assert!(!looks_like_valid_pattern("a{2,1}"));
        assert!(!looks_like_valid_pattern("*a"));
    }

    fn is_debug_name(label: &str) -> bool {
        !label.contains(' ') && label.chars().skip(1).any(|c| c.is_uppercase())
    }

    #[test]
    fn kind_labels_are_not_debug_names() {
        for kind in REACHABILITY_EVENT_KINDS {
            let label = crate::copy::reachability_event_label(kind);
            assert!(
                !is_debug_name(label) && label != format!("{kind:?}"),
                "{label}"
            );
        }
        for kind in ACTIVITY_KINDS {
            let label = activity_kind_label(kind);
            assert!(
                !is_debug_name(label) && label != format!("{kind:?}"),
                "{label}"
            );
        }
        for kind in INSTALL_CHANGE_KINDS {
            let label = install_kind_label(kind);
            assert!(!label.contains("Uninstalled"), "{label}");
        }
        assert_eq!(
            install_kind_label(InstallChangeKind::Uninstalled),
            "Removed"
        );
        for source in named_package_sources() {
            let label = package_source_name(&source);
            assert!(!matches!(label.as_str(), "WindowsRegistry" | "RpmOstree"));
        }
    }

    #[test]
    fn package_sources_are_named_by_tag_or_by_their_free_text() {
        assert_eq!(package_source_name(&PackageSourceKind::Winget), "Winget");
        assert_eq!(
            package_source_name(&PackageSourceKind::Other("custom".into())),
            "custom"
        );
    }
}
