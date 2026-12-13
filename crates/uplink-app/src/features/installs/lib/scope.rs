//! The package a timeline is narrowed to, and the range that shows a moment from it.

use uplink_proto::installs::{InstallEvent, PackageRecord, ReliabilityEvent};

use super::calendar::DAY_MS;
use crate::kit::range_picker::TimeRangePreset;

/// Key of [`PackageRecord::extra`] that holds the identity a package keeps across sources.
const IDENTITY_KEY: &str = "identity";

/// One package the timeline is narrowed to. The label and the identities are learned from the
/// first loaded event of the package, so a link only needs the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineScope {
    key: String,
    label: String,
    identity: Option<String>,
    app_identity_id: Option<String>,
}

impl TimelineScope {
    pub fn new(key: impl Into<String>) -> Self {
        let key = key.into();
        Self {
            label: key.clone(),
            key,
            identity: None,
            app_identity_id: None,
        }
    }

    /// Name shown on the chip: the package name once an event has been seen, else its key.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn matches_install(&self, event: &InstallEvent) -> bool {
        self.matches_package(&event.package)
    }

    fn matches_package(&self, package: &PackageRecord) -> bool {
        package.key.0 == self.key
            || self
                .identity
                .as_deref()
                .is_some_and(|id| package.extra.get(IDENTITY_KEY).map(String::as_str) == Some(id))
    }

    /// Reliability records belong to the package when they share its application identity.
    pub fn matches_reliability(&self, event: &ReliabilityEvent) -> bool {
        self.app_identity_id
            .as_deref()
            .is_some_and(|id| event.app_identity_id.as_deref() == Some(id))
    }

    /// Takes the name and identities from the first event that matches by key.
    pub fn learn(&mut self, events: &[InstallEvent]) {
        let Some(package) = events
            .iter()
            .map(|e| &e.package)
            .find(|p| p.key.0 == self.key)
        else {
            return;
        };
        self.label.clone_from(&package.name);
        self.identity = package.extra.get(IDENTITY_KEY).cloned();
        self.app_identity_id.clone_from(&package.app_identity_id);
    }
}

/// The range to show a scoped moment in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeRange {
    pub preset: TimeRangePreset,
    /// The moment is older than the longest range, so the timeline cannot show it.
    pub outside_history: bool,
}

impl ScopeRange {
    /// The smallest timeline preset whose window ending at `now_ms` contains `at_unix_ms`;
    /// the longest preset when none does.
    pub fn containing(at_unix_ms: i64, now_ms: i64) -> Self {
        let age = now_ms - at_unix_ms;
        let presets = TimeRangePreset::UP_TO_30_DAYS;
        match presets.iter().find(|p| age <= p.duration_ms()) {
            Some(&preset) => Self {
                preset,
                outside_history: false,
            },
            None => Self {
                preset: presets[presets.len() - 1],
                outside_history: true,
            },
        }
    }

    /// Days of history the longest preset keeps, for the note shown when a moment is older.
    pub fn history_days() -> i64 {
        TimeRangePreset::UP_TO_30_DAYS
            .last()
            .map_or(0, |p| p.duration_ms() / DAY_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::{event, package, reliability};
    use uplink_proto::installs::InstallEventKind;

    const NOW: i64 = 1_789_430_400_000;

    fn install(key: &str, identity: Option<&str>) -> InstallEvent {
        let mut e = event(InstallEventKind::Installed, NOW);
        e.package = package(key);
        if let Some(identity) = identity {
            e.package.extra.insert("identity".into(), identity.into());
        }
        e
    }

    #[test]
    fn an_install_matches_by_key_or_by_a_shared_identity() {
        let mut scope = TimelineScope::new("winget:Acme.Tool");
        let known = install("winget:Acme.Tool", Some("acme-tool"));
        scope.learn(std::slice::from_ref(&known));
        assert!(scope.matches_install(&known));
        assert!(scope.matches_install(&install("msi:{ABC}", Some("acme-tool"))));
        assert!(!scope.matches_install(&install("msi:{ABC}", Some("other"))));
        assert!(!scope.matches_install(&install("msi:{ABC}", None)));
    }

    #[test]
    fn learning_names_the_scope_after_the_package() {
        let mut scope = TimelineScope::new("deb:tool");
        assert_eq!(scope.label(), "deb:tool");
        let mut named = install("deb:tool", None);
        named.package.name = "Tool".into();
        scope.learn(&[install("deb:other", None), named]);
        assert_eq!(scope.label(), "Tool");
    }

    #[test]
    fn reliability_matches_by_application_identity() {
        let mut scope = TimelineScope::new("deb:tool");
        let mut crash = reliability(NOW);
        crash.app_identity_id = Some("exe:tool".into());
        assert!(!scope.matches_reliability(&crash), "nothing learned yet");

        let mut known = install("deb:tool", None);
        known.package.app_identity_id = Some("exe:tool".into());
        scope.learn(&[known]);
        assert!(scope.matches_reliability(&crash));
        crash.app_identity_id = Some("exe:other".into());
        assert!(!scope.matches_reliability(&crash));
        crash.app_identity_id = None;
        assert!(!scope.matches_reliability(&crash));
    }

    #[test]
    fn the_smallest_preset_that_holds_the_moment_is_chosen() {
        let ago = |days: i64| NOW - days * DAY_MS;
        let pick = |at| ScopeRange::containing(at, NOW);
        assert_eq!(pick(NOW - 60_000).preset, TimeRangePreset::FiveMinutes);
        assert_eq!(
            pick(ago(0) - 3_600_000 / 2).preset,
            TimeRangePreset::OneHour
        );
        assert_eq!(pick(ago(3)).preset, TimeRangePreset::SevenDays);
        assert_eq!(pick(ago(20)).preset, TimeRangePreset::ThirtyDays);
        assert!(!pick(ago(20)).outside_history);
        let old = pick(ago(45));
        assert_eq!(old.preset, TimeRangePreset::ThirtyDays);
        assert!(old.outside_history);
        assert_eq!(pick(NOW + 5_000).preset, TimeRangePreset::FiveMinutes);
    }
}
