//! [`RepairPlanner`]: finds stored `Uninstalled` plus `Installed` event pairs
//! that are really one update, so history recorded before identity pairing
//! existed can be merged once.
//!
//! Pure and OS neutral: it works on stored events and derives each
//! package's [`PackageIdentity`] from its fields when the event was stored
//! without one. Deliberately stricter than [`super::InventoryDiff::pair_updates`],
//! because merging stored history cannot be undone by the next scan:
//!
//! - only an `Uninstalled` and an `Installed` event of the same package
//!   source and identity pair, in either order (a per-user to machine move
//!   records the install first), at most [`PAIR_WINDOW_MS`] apart;
//! - the two must be neighbours in that identity's history: any other event
//!   of the identity between them, or sharing either timestamp (several
//!   side-by-side installs changing at once), blocks the pair;
//! - the version or the name must differ (an identical remove and reinstall
//!   stays as recorded);
//! - `Failed` and `Updated` events never pair;
//! - two events both found by startup reconciliation pair only when they
//!   carry the same timestamp, so they came from one diff rather than two
//!   unrelated baselines.
//!
//! Re-running on repaired data finds nothing: a merged pair is one `Updated`
//! event, which never pairs again.

use std::collections::BTreeMap;

use uplink_proto::installs::{InstallEvent, InstallEventKind, TimestampPrecision};
use uplink_proto::query::UnixMs;

use super::identity::PackageIdentity;

/// Widest gap between a removal and an install that may still be one update.
pub const PAIR_WINDOW_MS: i64 = 15 * 60 * 1000;

/// One stored removal and install to merge into a single update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPairing {
    /// Store id of the `Uninstalled` event, deleted by the repair.
    pub remove_id: i64,
    /// Store id of the `Installed` event, rewritten into the update.
    pub install_id: i64,
    pub removed: InstallEvent,
    pub installed: InstallEvent,
}

impl RepairPairing {
    /// The update the pair becomes: the installed record, timestamp and
    /// precision, with the removed record's version as `from_version`.
    pub fn merged(&self) -> InstallEvent {
        InstallEvent {
            kind: InstallEventKind::Updated {
                from_version: self.removed.package.version.clone(),
            },
            ..self.installed.clone()
        }
    }
}

/// Plans the pairs to merge; see the module docs for the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairPlanner {
    window_ms: i64,
}

impl Default for RepairPlanner {
    fn default() -> Self {
        Self::new(PAIR_WINDOW_MS)
    }
}

/// One event of an identity's history.
struct Entry<'a> {
    id: i64,
    event: &'a InstallEvent,
}

impl RepairPlanner {
    pub fn new(window_ms: i64) -> Self {
        Self {
            window_ms: window_ms.max(0),
        }
    }

    /// Pairs to merge among `events` (`(store id, event)`, any order),
    /// sorted by install id. The result does not depend on input order.
    pub fn plan(&self, events: &[(i64, InstallEvent)]) -> Vec<RepairPairing> {
        let mut histories: BTreeMap<(String, String), Vec<Entry<'_>>> = BTreeMap::new();
        for (id, event) in events {
            let Some(identity) = PackageIdentity::of(&event.package) else {
                continue;
            };
            let source = event.package.source.label().to_string();
            histories
                .entry((source, identity))
                .or_default()
                .push(Entry { id: *id, event });
        }
        let mut pairings = Vec::new();
        for history in histories.values_mut() {
            history.sort_by_key(|entry| (entry.event.ts_unix_ms, entry.id));
            self.pair_history(history, &mut pairings);
        }
        pairings.sort_by_key(|pairing| pairing.install_id);
        pairings
    }

    /// Walks one identity's history oldest first, pairing neighbours.
    fn pair_history(&self, history: &[Entry<'_>], out: &mut Vec<RepairPairing>) {
        let ts = |index: usize| history.get(index).map(|entry| entry.event.ts_unix_ms);
        let mut index = 0;
        while index + 1 < history.len() {
            let (first, second) = (&history[index], &history[index + 1]);
            let crowded =
                (index > 0 && ts(index - 1) == ts(index)) || ts(index + 2) == ts(index + 1);
            match self.pairing(first, second) {
                Some(pairing) if !crowded => {
                    out.push(pairing);
                    index += 2;
                }
                _ => index += 1,
            }
        }
    }

    fn pairing(&self, first: &Entry<'_>, second: &Entry<'_>) -> Option<RepairPairing> {
        let (removed, installed) = match (&first.event.kind, &second.event.kind) {
            (InstallEventKind::Uninstalled, InstallEventKind::Installed) => (first, second),
            (InstallEventKind::Installed, InstallEventKind::Uninstalled) => (second, first),
            _ => return None,
        };
        let gap: UnixMs = (installed.event.ts_unix_ms - removed.event.ts_unix_ms).abs();
        if gap > self.window_ms {
            return None;
        }
        let at_startup =
            |entry: &Entry<'_>| entry.event.precision == TimestampPrecision::ApproximateAtStartup;
        if at_startup(removed) && at_startup(installed) && gap != 0 {
            return None;
        }
        let (old, new) = (&removed.event.package, &installed.event.package);
        if old.version == new.version && old.name == new.name {
            return None;
        }
        Some(RepairPairing {
            remove_id: removed.id,
            install_id: installed.id,
            removed: removed.event.clone(),
            installed: installed.event.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::installs::{PackageKey, PackageRecord, PackageSourceKind};

    use super::*;

    const T0: UnixMs = 1_700_000_000_000;
    const MINUTE: i64 = 60_000;
    const DAY: i64 = 24 * 60 * MINUTE;

    fn registry(key: &str, name: &str, version: &str, publisher: &str) -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey(key.into()),
            name,
            PackageSourceKind::WindowsRegistry,
        );
        record.version = Some(version.into());
        record.publisher = Some(publisher.into());
        record.extra.insert("registry_root".into(), "hklm".into());
        record
    }

    fn keyed(name: &str, version: &str, key_name: &str) -> PackageRecord {
        let key = PackageKey::name_publisher(name, Some("Igor Pavlov"));
        let mut record = registry(&key.0, name, version, "Igor Pavlov");
        record.extra.insert("registry_key".into(), key_name.into());
        record
    }

    fn msi(product_code: &str, name: &str, version: &str) -> PackageRecord {
        let key = PackageKey::product_code(product_code);
        let mut record = registry(&key.0, name, version, "Python Software Foundation");
        record.extra.insert("windows_installer".into(), "1".into());
        record
            .extra
            .insert("registry_key".into(), format!("{{{product_code}}}"));
        record
    }

    fn msix(version: &str, folder: &str) -> PackageRecord {
        let source = PackageSourceKind::Msix;
        let mut record = PackageRecord::new(
            PackageKey("msix:Contoso.App_8wekyb3d8bbwe".into()),
            "Contoso App",
            source,
        );
        record.version = Some(version.into());
        record.install_location = Some(format!(r"C:\Program Files\WindowsApps\{folder}"));
        record.extra.insert(
            "msix_family_name".into(),
            "Contoso.App_8wekyb3d8bbwe".into(),
        );
        record
    }

    fn dpkg(name: &str, version: &str) -> PackageRecord {
        let source = PackageSourceKind::Dpkg;
        let mut record = PackageRecord::new(PackageKey::source_name(&source, name), name, source);
        record.version = Some(version.into());
        record.extra.insert("arch".into(), "amd64".into());
        record
    }

    fn event(package: PackageRecord, kind: InstallEventKind, ts: UnixMs) -> InstallEvent {
        InstallEvent {
            detected_by: package.source.clone(),
            package,
            kind,
            ts_unix_ms: ts,
            precision: TimestampPrecision::Detected,
        }
    }

    fn removed(package: PackageRecord, ts: UnixMs) -> InstallEvent {
        event(package, InstallEventKind::Uninstalled, ts)
    }

    fn installed(package: PackageRecord, ts: UnixMs) -> InstallEvent {
        event(package, InstallEventKind::Installed, ts)
    }

    fn numbered(events: Vec<InstallEvent>) -> Vec<(i64, InstallEvent)> {
        events
            .into_iter()
            .enumerate()
            .map(|(index, event)| (index as i64 + 1, event))
            .collect()
    }

    fn ids(pairings: &[RepairPairing]) -> Vec<(i64, i64)> {
        pairings
            .iter()
            .map(|pairing| (pairing.remove_id, pairing.install_id))
            .collect()
    }

    /// `events` with every pairing merged, as the store would hold them.
    fn apply(
        events: &[(i64, InstallEvent)],
        pairings: &[RepairPairing],
    ) -> Vec<(i64, InstallEvent)> {
        events
            .iter()
            .filter(|(id, _)| !pairings.iter().any(|p| p.remove_id == *id))
            .map(
                |(id, event)| match pairings.iter().find(|p| p.install_id == *id) {
                    Some(pairing) => (*id, pairing.merged()),
                    None => (*id, event.clone()),
                },
            )
            .collect()
    }

    fn plan(events: &[(i64, InstallEvent)]) -> Vec<RepairPairing> {
        RepairPlanner::default().plan(events)
    }

    #[test]
    fn a_versioned_display_name_pair_merges_into_an_update() {
        let events = numbered(vec![
            removed(keyed("7-Zip 23.01 (x64)", "23.01", "7-Zip"), T0),
            installed(keyed("7-Zip 24.08 (x64)", "24.08", "7-Zip"), T0),
        ]);
        let pairings = plan(&events);
        assert_eq!(ids(&pairings), [(1, 2)]);
        let merged = pairings[0].merged();
        assert_eq!(
            merged.kind,
            InstallEventKind::Updated {
                from_version: Some("23.01".into())
            }
        );
        assert_eq!(merged.package.name, "7-Zip 24.08 (x64)");
        assert_eq!(merged.ts_unix_ms, T0);
    }

    #[test]
    fn a_new_msi_product_code_with_the_same_product_merges() {
        let events = numbered(vec![
            removed(
                msi(
                    "11111111-1111-1111-1111-111111111111",
                    "Python 3.12.4 (64-bit)",
                    "3.12.4150.0",
                ),
                T0,
            ),
            installed(
                msi(
                    "22222222-2222-2222-2222-222222222222",
                    "Python 3.12.5 (64-bit)",
                    "3.12.5150.0",
                ),
                T0 + 2 * MINUTE,
            ),
        ]);
        assert_eq!(ids(&plan(&events)), [(1, 2)]);
    }

    #[test]
    fn an_msix_path_change_merges() {
        let events = numbered(vec![
            removed(
                msix("1.2.3.0", "Contoso.App_1.2.3.0_x64__8wekyb3d8bbwe"),
                T0,
            ),
            installed(
                msix("1.3.0.0", "Contoso.App_1.3.0.0_x64__8wekyb3d8bbwe"),
                T0 + 30_000,
            ),
        ]);
        assert_eq!(ids(&plan(&events)), [(1, 2)]);
    }

    #[test]
    fn an_install_recorded_before_the_removal_still_merges() {
        let events = numbered(vec![
            installed(keyed("7-Zip 24.08 (x64)", "24.08", "7-Zip"), T0),
            removed(keyed("7-Zip 23.01 (x64)", "23.01", "7-Zip"), T0 + MINUTE),
        ]);
        let pairings = plan(&events);
        assert_eq!(ids(&pairings), [(2, 1)]);
        assert_eq!(
            pairings[0].merged().ts_unix_ms,
            T0,
            "keeps the install's time"
        );
    }

    #[test]
    fn a_linux_kernel_abi_bump_merges() {
        let events = numbered(vec![
            removed(dpkg("linux-image-6.8.0-45-generic", "6.8.0-45.45"), T0),
            installed(dpkg("linux-image-6.8.0-50-generic", "6.8.0-50.51"), T0),
        ]);
        assert_eq!(ids(&plan(&events)), [(1, 2)]);
    }

    #[test]
    fn multi_root_version_flips_stay_updates() {
        let flip = |version: &str| keyed("Tool", version, "Tool");
        let events = numbered(vec![
            event(
                flip("1.1"),
                InstallEventKind::Updated {
                    from_version: Some("1.0".into()),
                },
                T0,
            ),
            event(
                flip("1.0"),
                InstallEventKind::Updated {
                    from_version: Some("1.1".into()),
                },
                T0 + MINUTE,
            ),
        ]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn an_uninstall_followed_by_an_unrelated_install_stays() {
        let events = numbered(vec![
            removed(keyed("7-Zip 23.01 (x64)", "23.01", "7-Zip"), T0),
            installed(
                registry(
                    "np:notepad++|notepad++ team",
                    "Notepad++",
                    "8.6",
                    "Notepad++ Team",
                ),
                T0,
            ),
        ]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn events_days_apart_stay() {
        let app = |version: &str| keyed("Tool", version, "Tool");
        let events = numbered(vec![
            installed(app("1.0"), T0),
            removed(app("1.0"), T0 + 3 * DAY),
            installed(app("2.0"), T0 + 6 * DAY),
        ]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn the_window_is_inclusive_and_nothing_beyond_it_pairs() {
        let app = |version: &str| keyed("Tool", version, "Tool");
        let at = |gap| {
            numbered(vec![
                removed(app("1.0"), T0),
                installed(app("2.0"), T0 + gap),
            ])
        };
        assert_eq!(ids(&plan(&at(PAIR_WINDOW_MS))), [(1, 2)]);
        assert!(plan(&at(PAIR_WINDOW_MS + 1)).is_empty());
    }

    #[test]
    fn an_identical_remove_and_reinstall_stays() {
        let app = || keyed("Tool", "1.0", "Tool");
        let events = numbered(vec![removed(app(), T0), installed(app(), T0 + MINUTE)]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn a_failed_install_between_them_blocks_the_pair_and_never_pairs() {
        let app = |version: &str| keyed("Tool", version, "Tool");
        let events = numbered(vec![
            removed(app("1.0"), T0),
            event(
                app("2.0"),
                InstallEventKind::Failed {
                    reason: "1603".into(),
                },
                T0 + MINUTE,
            ),
            installed(app("2.0"), T0 + 2 * MINUTE),
        ]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn side_by_side_changes_at_one_timestamp_are_left_alone() {
        let app = |version: &str| keyed("Tool", version, "Tool");
        let events = numbered(vec![
            removed(app("1.0"), T0),
            removed(app("2.0"), T0),
            installed(app("1.1"), T0),
            installed(app("2.1"), T0),
        ]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn startup_baselines_pair_only_from_one_diff() {
        let app = |version: &str| keyed("Tool", version, "Tool");
        let at_startup = |mut event: InstallEvent| {
            event.precision = TimestampPrecision::ApproximateAtStartup;
            event
        };
        let apart = numbered(vec![
            at_startup(removed(app("1.0"), T0)),
            at_startup(installed(app("2.0"), T0 + MINUTE)),
        ]);
        assert!(plan(&apart).is_empty());
        let together = numbered(vec![
            at_startup(removed(app("1.0"), T0)),
            at_startup(installed(app("2.0"), T0)),
        ]);
        assert_eq!(ids(&plan(&together)), [(1, 2)]);
    }

    #[test]
    fn different_sources_never_pair() {
        let mut from_registry = msix("1.0.0.0", "Contoso.App_1.0.0.0_x64__8wekyb3d8bbwe");
        from_registry.source = PackageSourceKind::WindowsRegistry;
        let events = numbered(vec![
            removed(from_registry, T0),
            installed(
                msix("1.1.0.0", "Contoso.App_1.1.0.0_x64__8wekyb3d8bbwe"),
                T0,
            ),
        ]);
        assert!(plan(&events).is_empty());
    }

    #[test]
    fn repeated_updates_pair_each_neighbouring_couple_once() {
        let app = |version: &str| keyed(&format!("Tool {version}"), version, "Tool");
        let events = numbered(vec![
            removed(app("1.0"), T0),
            installed(app("1.1"), T0),
            removed(app("1.1"), T0 + DAY),
            installed(app("1.2"), T0 + DAY + MINUTE),
        ]);
        assert_eq!(ids(&plan(&events)), [(1, 2), (3, 4)]);
    }

    #[test]
    fn planning_is_order_independent_and_idempotent() {
        let events = numbered(vec![
            removed(keyed("7-Zip 23.01 (x64)", "23.01", "7-Zip"), T0),
            installed(keyed("7-Zip 24.08 (x64)", "24.08", "7-Zip"), T0),
            removed(
                dpkg("linux-image-6.8.0-45-generic", "6.8.0-45.45"),
                T0 + DAY,
            ),
            installed(
                dpkg("linux-image-6.8.0-50-generic", "6.8.0-50.51"),
                T0 + DAY,
            ),
            removed(dpkg("htop", "3.2"), T0 + 2 * DAY),
        ]);
        let pairings = plan(&events);
        assert_eq!(ids(&pairings), [(1, 2), (3, 4)]);

        let mut reversed = events.clone();
        reversed.reverse();
        assert_eq!(plan(&reversed), pairings);

        let repaired = apply(&events, &pairings);
        assert_eq!(repaired.len(), 3);
        assert!(plan(&repaired).is_empty());
    }
}
