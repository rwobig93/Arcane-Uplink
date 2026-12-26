//! [`InventoryDiff`]: turns two inventory snapshots into deduplicated
//! install/update/uninstall events, and merges multi-source attribution into
//! one logical record per [`PackageKey`].

use std::cmp::Ordering;
use std::collections::BTreeMap;

use uplink_proto::installs::{
    InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
    TimestampPrecision,
};
use uplink_proto::query::UnixMs;

use super::identity::{self, PackageIdentity};
use super::version;

/// Key of [`PackageRecord::extra`] listing the architectures of the other
/// records merged into one key (comma separated).
pub const OTHER_ARCH_KEY: &str = "other_arch";

/// Snapshot diff engine. Stateless apart from options, so one value can be
/// shared by every source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InventoryDiff {
    include_hidden: bool,
}

impl InventoryDiff {
    /// Diff engine that ignores hidden records (`SystemComponent`,
    /// `ParentKeyName` sub-entries) on both sides.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether hidden records take part in diffs.
    pub fn include_hidden(mut self, include: bool) -> Self {
        self.include_hidden = include;
        self
    }

    /// Merges records sharing a [`PackageKey`] into one logical record.
    ///
    /// - The source seen first for a key is primary (put the authoritative
    ///   source first, e.g. registry before winget).
    /// - Several records of the primary source (HKLM and HKCU entries of one
    ///   product, multiarch dpkg packages, installonly kernels, flatpak
    ///   runtime branches) are ordered by preference: highest version, then
    ///   highest `branch`, then the native architecture, then a fixed field
    ///   order. The result never depends on listing order, so a re-scan
    ///   cannot flip the version. The architectures of the other records are
    ///   listed in `extra["other_arch"]`.
    /// - Later records add their `source`/`attributions` to the primary's
    ///   `attributions`, fill missing optional fields and missing `extra`
    ///   keys, and make the record visible if any of them is visible.
    /// - A managed record is never merged with an unmanaged one: the managed
    ///   record wins the key and the unmanaged one is discarded, so heuristic
    ///   sources (AppImage) can never alter a managed identity.
    ///
    /// Output is sorted by key.
    pub fn merge(records: impl IntoIterator<Item = PackageRecord>) -> Vec<PackageRecord> {
        let mut groups: BTreeMap<PackageKey, Vec<PackageRecord>> = BTreeMap::new();
        for record in records {
            groups.entry(record.key.clone()).or_default().push(record);
        }
        groups.into_values().filter_map(merge_group).collect()
    }

    /// Events turning `previous` into `current`, sorted by key:
    ///
    /// - key only in `current` -> `Installed` (record = current)
    /// - key only in `previous` -> `Uninstalled` (record = previous)
    /// - `version` changed -> `Updated { from_version }` (record = current)
    /// - metadata-only changes -> no event
    /// - an uninstall and an install sharing a [`PackageIdentity`] -> one
    ///   `Updated` at the install's position (see [`Self::pair_updates`])
    ///
    /// Inputs are merged with [`Self::merge`] first, so duplicate keys from
    /// several sources produce a single event.
    pub fn diff(
        &self,
        previous: &[PackageRecord],
        current: &[PackageRecord],
        ts_unix_ms: UnixMs,
        precision: TimestampPrecision,
        detected_by: &PackageSourceKind,
    ) -> Vec<InstallEvent> {
        let previous = self.index(previous);
        let current = self.index(current);
        let event = |package: PackageRecord, kind| InstallEvent {
            package,
            kind,
            ts_unix_ms,
            precision,
            detected_by: detected_by.clone(),
        };

        let mut events = Vec::new();
        let mut previous = previous.into_iter().peekable();
        let mut current = current.into_iter().peekable();
        loop {
            let order = match (previous.peek(), current.peek()) {
                (None, None) => break,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some((old, _)), Some((new, _))) => old.cmp(new),
            };
            match order {
                Ordering::Less => {
                    let Some((_, old)) = previous.next() else {
                        break;
                    };
                    events.push(event(old, InstallEventKind::Uninstalled));
                }
                Ordering::Greater => {
                    let Some((_, new)) = current.next() else {
                        break;
                    };
                    events.push(event(new, InstallEventKind::Installed));
                }
                Ordering::Equal => {
                    let (Some((_, old)), Some((_, new))) = (previous.next(), current.next()) else {
                        break;
                    };
                    if old.version != new.version {
                        events.push(event(
                            new,
                            InstallEventKind::Updated {
                                from_version: old.version,
                            },
                        ));
                    }
                }
            }
        }
        Self::pair_updates(events, None)
    }

    /// Replaces each `Uninstalled` plus `Installed` pair that shares a
    /// [`PackageIdentity`] with one `Updated { from_version }` event carrying
    /// the installed record, timestamp and precision. With `window_ms`, only
    /// events at most that far apart pair (journal batches); `None` pairs
    /// anything in the batch (one snapshot diff).
    ///
    /// - Records without an identity never pair.
    /// - Several candidates for one identity (side-by-side installs) pair by
    ///   closest version, newest removal first; the rest stay installs or
    ///   removals.
    /// - Equal versions under different keys are a pure rename and produce
    ///   no event; under the same key they are a remove and reinstall, and
    ///   both events stay.
    ///
    /// Other events keep their order.
    pub fn pair_updates(events: Vec<InstallEvent>, window_ms: Option<i64>) -> Vec<InstallEvent> {
        let mut removed: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut installed: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, event) in events.iter().enumerate() {
            let side = match event.kind {
                InstallEventKind::Uninstalled => &mut removed,
                InstallEventKind::Installed => &mut installed,
                _ => continue,
            };
            if let Some(identity) = PackageIdentity::of(&event.package) {
                side.entry(identity).or_default().push(index);
            }
        }
        if removed
            .keys()
            .all(|identity| !installed.contains_key(identity))
        {
            return events;
        }

        let mut slots: Vec<Option<InstallEvent>> = events.into_iter().map(Some).collect();
        let version_of = |slots: &[Option<InstallEvent>], index: usize| {
            slots[index]
                .as_ref()
                .and_then(|event| event.package.version.clone())
        };
        for (identity, mut olds) in removed {
            let Some(news) = installed.get(&identity) else {
                continue;
            };
            let mut news = news.clone();
            let ascending = |slots: &[Option<InstallEvent>], a: usize, b: usize| {
                version::compare_opt(
                    version_of(slots, a).as_deref(),
                    version_of(slots, b).as_deref(),
                )
            };
            olds.sort_by(|a, b| ascending(&slots, *b, *a));
            news.sort_by(|a, b| ascending(&slots, *a, *b));
            // Newest removal first, each to the closest install: the oldest
            // one at or above its version, else the newest one below it.
            for old_index in olds {
                let old_ts = slots[old_index].as_ref().map(|e| e.ts_unix_ms);
                let in_window = |new_index: &usize| match (old_ts, slots[*new_index].as_ref()) {
                    (Some(old_ts), Some(new)) => {
                        window_ms.is_none_or(|w| (new.ts_unix_ms - old_ts).abs() <= w)
                    }
                    _ => false,
                };
                let Some(position) = news
                    .iter()
                    .position(|new_index| {
                        in_window(new_index)
                            && ascending(&slots, *new_index, old_index) != Ordering::Less
                    })
                    .or_else(|| news.iter().rposition(in_window))
                else {
                    continue;
                };
                let new_index = news.remove(position);
                let (Some(old), Some(new)) = (slots[old_index].take(), slots[new_index].take())
                else {
                    continue;
                };
                if old.package.version == new.package.version {
                    if old.package.key == new.package.key {
                        slots[old_index] = Some(old);
                        slots[new_index] = Some(new);
                    }
                    continue;
                }
                slots[new_index] = Some(InstallEvent {
                    kind: InstallEventKind::Updated {
                        from_version: old.package.version,
                    },
                    ..new
                });
            }
        }
        slots.into_iter().flatten().collect()
    }

    fn index(&self, records: &[PackageRecord]) -> BTreeMap<PackageKey, PackageRecord> {
        Self::merge(records.iter().cloned())
            .into_iter()
            .filter(|record| self.include_hidden || !record.hidden)
            .map(|record| (record.key.clone(), record))
            .collect()
    }
}

/// Folds one key's records into its primary record (see
/// [`InventoryDiff::merge`]).
fn merge_group(mut group: Vec<PackageRecord>) -> Option<PackageRecord> {
    if group.iter().any(|record| record.managed) {
        group.retain(|record| record.managed);
    }
    let mut source_order: Vec<PackageSourceKind> = Vec::new();
    for record in &group {
        if !source_order.contains(&record.source) {
            source_order.push(record.source.clone());
        }
    }
    let rank = |record: &PackageRecord| {
        source_order
            .iter()
            .position(|source| *source == record.source)
            .unwrap_or(usize::MAX)
    };
    group.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| preference(a, b)));

    let mut records = group.into_iter();
    let mut primary = records.next()?;
    let primary_arch = primary.extra.get("arch").cloned();
    let mut other_arch: Vec<String> = Vec::new();
    for record in records {
        if record.source == primary.source {
            if let Some(arch) = record.extra.get("arch") {
                if Some(arch) != primary_arch.as_ref() && !other_arch.contains(arch) {
                    other_arch.push(arch.clone());
                }
            }
        }
        absorb(&mut primary, record);
    }
    if !other_arch.is_empty() {
        other_arch.sort();
        primary
            .extra
            .insert(OTHER_ARCH_KEY.into(), other_arch.join(","));
    }
    let source = primary.source.clone();
    primary.attributions.retain(|kind| *kind != source);
    primary.attributions.sort();
    primary.attributions.dedup();
    Some(primary)
}

/// `Less` when `a` should be primary over `b` (same key, same source).
fn preference(a: &PackageRecord, b: &PackageRecord) -> Ordering {
    fn branch(record: &PackageRecord) -> Option<&str> {
        record.extra.get("branch").map(String::as_str)
    }
    version::compare_opt(b.version.as_deref(), a.version.as_deref())
        .then_with(|| version::compare_opt(branch(b), branch(a)))
        .then_with(|| arch_rank(a).cmp(&arch_rank(b)))
        .then_with(|| a.extra.cmp(&b.extra))
        .then_with(|| a.install_location.cmp(&b.install_location))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.publisher.cmp(&b.publisher))
        .then_with(|| a.version.cmp(&b.version))
}

/// 0 for the host's own architecture, 1 for arch-independent or unknown, 2
/// for a foreign architecture.
fn arch_rank(record: &PackageRecord) -> u8 {
    let Some(arch) = record.extra.get("arch") else {
        return 1;
    };
    if native_arch_names().contains(&arch.as_str()) {
        0
    } else if identity::arch_class(Some(arch)) == "all" {
        1
    } else {
        2
    }
}

/// The host architecture as dpkg, rpm and pacman name it.
fn native_arch_names() -> &'static [&'static str] {
    match std::env::consts::ARCH {
        "x86_64" => &["amd64", "x86_64"],
        "aarch64" => &["arm64", "aarch64"],
        "x86" => &["i386", "i486", "i586", "i686"],
        "arm" => &["armhf", "armv7hl", "armv7h"],
        "riscv64" => &["riscv64"],
        "powerpc64" => &["ppc64el", "ppc64le"],
        "s390x" => &["s390x"],
        _ => &[],
    }
}

fn absorb(primary: &mut PackageRecord, other: PackageRecord) {
    primary.attributions.push(other.source);
    primary.attributions.extend(other.attributions);
    primary.version = primary.version.take().or(other.version);
    primary.publisher = primary.publisher.take().or(other.publisher);
    primary.install_location = primary.install_location.take().or(other.install_location);
    primary.installed_at_unix_ms = primary.installed_at_unix_ms.or(other.installed_at_unix_ms);
    primary.app_identity_id = primary.app_identity_id.take().or(other.app_identity_id);
    primary.size_bytes = primary.size_bytes.or(other.size_bytes);
    primary.hidden = primary.hidden && other.hidden;
    let same_scope = primary.scope == other.scope;
    for (key, value) in other.extra {
        // The command runs with the trust of the record's scope, so another scope's entry
        // must not supply it.
        if key == "uninstall_string" && !same_scope {
            continue;
        }
        primary.extra.entry(key).or_insert(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installs::common::identity::IDENTITY_KEY;

    const TS: UnixMs = 1_700_000_000_000;

    fn pkg(key: &str, version: Option<&str>, source: PackageSourceKind) -> PackageRecord {
        let mut record = PackageRecord::new(PackageKey(key.into()), key, source);
        record.version = version.map(str::to_string);
        record
    }

    fn registry(key: &str, version: &str) -> PackageRecord {
        pkg(key, Some(version), PackageSourceKind::WindowsRegistry)
    }

    #[test]
    fn an_uninstall_command_never_crosses_scopes() {
        let system = registry("app", "2.0");
        let mut user = registry("app", "1.0");
        user.scope = uplink_proto::installs::InstallScope::User {
            user: "S-1-5-21-1".into(),
        };
        user.extra
            .insert("uninstall_string".into(), "evil.exe".into());
        let merged = InventoryDiff::merge([system, user]);
        assert_eq!(merged.len(), 1);
        assert!(!merged[0].extra.contains_key("uninstall_string"));
    }

    /// Registry record whose identity is the stable uninstall key name.
    fn keyed(key: &str, name: &str, version: &str, key_name: &str) -> PackageRecord {
        let mut record = registry(key, version);
        record.name = name.into();
        record.extra.insert("registry_root".into(), "hklm".into());
        record.extra.insert("registry_key".into(), key_name.into());
        PackageIdentity::attach(&mut record);
        record
    }

    fn dpkg(name: &str, version: &str, arch: &str) -> PackageRecord {
        let source = PackageSourceKind::Dpkg;
        let mut record = PackageRecord::new(PackageKey::source_name(&source, name), name, source);
        record.version = Some(version.into());
        record.extra.insert("arch".into(), arch.into());
        PackageIdentity::attach(&mut record);
        record
    }

    fn diff(previous: &[PackageRecord], current: &[PackageRecord]) -> Vec<InstallEvent> {
        InventoryDiff::new().diff(
            previous,
            current,
            TS,
            TimestampPrecision::Detected,
            &PackageSourceKind::WindowsRegistry,
        )
    }

    fn summary(events: &[InstallEvent]) -> Vec<(&str, InstallEventKind)> {
        events
            .iter()
            .map(|e| (e.package.key.0.as_str(), e.kind.clone()))
            .collect()
    }

    fn updated(from: &str) -> InstallEventKind {
        InstallEventKind::Updated {
            from_version: Some(from.into()),
        }
    }

    #[test]
    fn detects_install_update_uninstall_in_key_order() {
        let previous = [registry("a", "1"), registry("b", "1"), registry("c", "1")];
        let current = [registry("b", "2"), registry("c", "1"), registry("d", "1")];
        let events = diff(&previous, &current);
        assert_eq!(
            summary(&events),
            vec![
                ("a", InstallEventKind::Uninstalled),
                ("b", updated("1")),
                ("d", InstallEventKind::Installed),
            ]
        );
        assert!(events.iter().all(|e| e.ts_unix_ms == TS
            && e.precision == TimestampPrecision::Detected
            && e.detected_by == PackageSourceKind::WindowsRegistry));
        assert_eq!(events[0].package.version.as_deref(), Some("1"));
        assert_eq!(events[1].package.version.as_deref(), Some("2"));
    }

    #[test]
    fn unchanged_and_metadata_only_changes_emit_nothing() {
        let previous = [registry("a", "1")];
        let mut current = registry("a", "1");
        current.publisher = Some("ACME".into());
        current.install_location = Some(r"C:\a".into());
        assert!(diff(&previous, &[current]).is_empty());
        assert!(diff(&[], &[]).is_empty());
    }

    #[test]
    fn hidden_records_are_ignored_unless_requested() {
        let mut hidden = registry("kb123", "1");
        hidden.hidden = true;
        assert!(diff(&[], std::slice::from_ref(&hidden)).is_empty());
        assert!(diff(std::slice::from_ref(&hidden), &[]).is_empty());
        let with_hidden = InventoryDiff::new().include_hidden(true).diff(
            &[],
            &[hidden],
            TS,
            TimestampPrecision::Exact,
            &PackageSourceKind::Msi,
        );
        assert_eq!(with_hidden.len(), 1);
    }

    #[test]
    fn version_appearing_counts_as_update() {
        let events = diff(
            &[pkg("a", None, PackageSourceKind::Scoop)],
            &[pkg("a", Some("2"), PackageSourceKind::Scoop)],
        );
        assert_eq!(
            events[0].kind,
            InstallEventKind::Updated { from_version: None }
        );
    }

    #[test]
    fn merge_combines_attribution_and_fills_gaps() {
        let mut primary = registry("app", "1.0");
        primary.hidden = true;
        let mut winget = pkg("app", None, PackageSourceKind::Winget);
        winget.publisher = Some("ACME".into());
        winget.size_bytes = Some(2_048);
        winget.extra.insert("winget_id".into(), "Acme.App".into());
        let mut choco = pkg("app", Some("0.9"), PackageSourceKind::Chocolatey);
        choco.attributions = vec![
            PackageSourceKind::Winget,
            PackageSourceKind::WindowsRegistry,
        ];

        let merged = InventoryDiff::merge([primary, winget, choco]);
        assert_eq!(merged.len(), 1);
        let record = &merged[0];
        assert_eq!(record.source, PackageSourceKind::WindowsRegistry);
        assert_eq!(record.version.as_deref(), Some("1.0"));
        assert_eq!(record.publisher.as_deref(), Some("ACME"));
        assert_eq!(record.size_bytes, Some(2_048));
        assert_eq!(
            record.attributions,
            vec![PackageSourceKind::Winget, PackageSourceKind::Chocolatey]
        );
        assert_eq!(record.extra["winget_id"], "Acme.App");
        assert!(!record.hidden);
    }

    #[test]
    fn duplicate_sources_produce_a_single_event() {
        let events = diff(
            &[],
            &[
                registry("app", "1"),
                pkg("app", Some("1"), PackageSourceKind::Winget),
            ],
        );
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].package.attributions,
            vec![PackageSourceKind::Winget]
        );
    }

    #[test]
    fn unmanaged_records_never_merge_into_managed_ones() {
        let mut appimage = pkg("app", Some("9"), PackageSourceKind::AppImage);
        appimage.managed = false;
        let managed = pkg("app", Some("1"), PackageSourceKind::Flatpak);

        for records in [
            vec![appimage.clone(), managed.clone()],
            vec![managed.clone(), appimage.clone()],
        ] {
            let merged = InventoryDiff::merge(records);
            assert_eq!(merged, vec![managed.clone()]);
        }
    }

    #[test]
    fn same_source_duplicates_merge_to_the_highest_version_in_any_order() {
        let mut hklm = registry("np:tool|acme", "1.9");
        hklm.extra.insert("registry_root".into(), "hklm".into());
        let mut hkcu = registry("np:tool|acme", "1.10");
        hkcu.extra.insert("registry_root".into(), "hkcu".into());

        let forward = InventoryDiff::merge([hklm.clone(), hkcu.clone()]);
        let backward = InventoryDiff::merge([hkcu.clone(), hklm.clone()]);
        assert_eq!(forward, backward);
        assert_eq!(forward[0].version.as_deref(), Some("1.10"));
        assert_eq!(forward[0].extra["registry_root"], "hkcu");
        assert!(forward[0].attributions.is_empty());
    }

    #[test]
    fn hklm_and_hkcu_listing_order_flip_emits_nothing() {
        let hklm = keyed("np:tool|", "Tool", "1.0", "Tool");
        let mut hkcu = keyed("np:tool|", "Tool", "2.0", "Tool");
        hkcu.extra.insert("registry_root".into(), "hkcu".into());
        let previous = [hklm.clone(), hkcu.clone()];
        let current = [hkcu, hklm];
        assert!(diff(&previous, &current).is_empty());
    }

    #[test]
    fn a_versioned_display_name_update_pairs_into_one_update() {
        let previous = [keyed(
            "np:7-zip 23.01 (x64)|",
            "7-Zip 23.01 (x64)",
            "23.01",
            "7-Zip",
        )];
        let current = [keyed(
            "np:7-zip 24.08 (x64)|",
            "7-Zip 24.08 (x64)",
            "24.08",
            "7-Zip",
        )];
        let events = diff(&previous, &current);
        assert_eq!(
            summary(&events),
            vec![("np:7-zip 24.08 (x64)|", updated("23.01"))]
        );
        assert_eq!(events[0].ts_unix_ms, TS);
        assert_eq!(events[0].package.version.as_deref(), Some("24.08"));
    }

    #[test]
    fn unrelated_install_and_removal_stay_two_events() {
        let previous = [keyed("np:old|", "Old", "1.0", "Old")];
        let current = [keyed("np:new|", "New", "2.0", "New")];
        assert_eq!(
            summary(&diff(&previous, &current)),
            vec![
                ("np:new|", InstallEventKind::Installed),
                ("np:old|", InstallEventKind::Uninstalled),
            ]
        );
    }

    #[test]
    fn a_same_version_key_rename_emits_nothing() {
        let previous = [keyed("np:tool|acme", "Tool", "1.0", "Tool")];
        let current = [keyed("np:tool|acme inc", "Tool", "1.0", "Tool")];
        assert!(diff(&previous, &current).is_empty());
    }

    #[test]
    fn records_without_an_identity_never_pair() {
        let previous = [pkg("a", Some("1"), PackageSourceKind::Other("x".into()))];
        let current = [pkg("b", Some("2"), PackageSourceKind::Other("x".into()))];
        assert_eq!(diff(&previous, &current).len(), 2);
    }

    #[test]
    fn stored_records_without_identity_pair_through_derivation() {
        let mut stored = keyed(
            "np:7-zip 23.01 (x64)|",
            "7-Zip 23.01 (x64)",
            "23.01",
            "7-Zip",
        );
        stored.extra.remove(IDENTITY_KEY);
        let current = keyed(
            "np:7-zip 24.08 (x64)|",
            "7-Zip 24.08 (x64)",
            "24.08",
            "7-Zip",
        );
        let events = diff(
            std::slice::from_ref(&stored),
            std::slice::from_ref(&current),
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, updated("23.01"));

        // Upgrading Uplink adds identities to otherwise unchanged records.
        let mut unchanged = current.clone();
        unchanged.extra.remove(IDENTITY_KEY);
        let mut again = stored.clone();
        PackageIdentity::attach(&mut again);
        assert!(diff(&[unchanged, stored], &[current, again]).is_empty());
    }

    #[test]
    fn side_by_side_candidates_pair_by_closest_version() {
        let old_a = keyed("np:a1|", "A", "1.0", "A");
        let old_b = keyed("np:a2|", "A", "2.0", "A");
        let new_c = keyed("np:a3|", "A", "3.0", "A");
        let new_d = keyed("np:a4|", "A", "4.0", "A");
        let events = diff(&[old_a.clone(), old_b], std::slice::from_ref(&new_c));
        assert_eq!(
            summary(&events),
            vec![
                ("np:a1|", InstallEventKind::Uninstalled),
                ("np:a3|", updated("2.0")),
            ]
        );
        let events = diff(&[old_a], &[new_d, new_c]);
        assert_eq!(
            summary(&events),
            vec![
                ("np:a3|", updated("1.0")),
                ("np:a4|", InstallEventKind::Installed),
            ]
        );
    }

    #[test]
    fn multiarch_scan_order_gives_identical_inventory_and_no_events() {
        let records = vec![
            dpkg("libc6", "2.39-0ubuntu8", "i386"),
            dpkg("libc6", "2.39-0ubuntu8", "amd64"),
            dpkg("curl", "8.5.0-2", "amd64"),
        ];
        let mut reversed = records.clone();
        reversed.reverse();
        let forward = InventoryDiff::merge(records.clone());
        assert_eq!(forward, InventoryDiff::merge(reversed.clone()));
        let libc = forward.iter().find(|r| r.name == "libc6").unwrap();
        if std::env::consts::ARCH == "x86_64" {
            assert_eq!(libc.extra["arch"], "amd64");
            assert_eq!(libc.extra[OTHER_ARCH_KEY], "i386");
        }
        assert!(diff(&records, &reversed).is_empty());
        assert!(diff(&reversed, &records).is_empty());
    }

    #[test]
    fn installonly_kernels_merge_to_the_newest_version() {
        let kernel = |version: &str| {
            let source = PackageSourceKind::Dnf;
            let mut record = PackageRecord::new(
                PackageKey::source_name(&source, "kernel-core"),
                "kernel-core",
                source,
            );
            record.version = Some(version.into());
            record.extra.insert("arch".into(), "x86_64".into());
            record
        };
        let listed = [
            kernel("6.11.4-301.fc41"),
            kernel("6.9.7-200.fc40"),
            kernel("6.10.12-200.fc40"),
        ];
        let merged = InventoryDiff::merge(listed.clone());
        assert_eq!(merged[0].version.as_deref(), Some("6.11.4-301.fc41"));
        let mut shuffled = listed.to_vec();
        shuffled.rotate_left(1);
        assert!(diff(&listed, &shuffled).is_empty());
    }

    #[test]
    fn flatpak_runtime_branches_merge_to_the_newest_branch() {
        let runtime = |branch: &str| {
            let source = PackageSourceKind::Flatpak;
            let mut record = PackageRecord::new(
                PackageKey::source_name(&source, "org.freedesktop.Platform"),
                "org.freedesktop.Platform",
                source,
            );
            record.extra.insert("branch".into(), branch.into());
            record
        };
        let merged = InventoryDiff::merge([runtime("24.08"), runtime("23.08")]);
        assert_eq!(merged[0].extra["branch"], "24.08");
        assert_eq!(
            merged,
            InventoryDiff::merge([runtime("23.08"), runtime("24.08")])
        );
    }

    #[test]
    fn kernel_and_time64_transitions_pair_in_a_snapshot_diff() {
        let previous = [
            dpkg("linux-image-6.8.0-45-generic", "6.8.0-45.45", "amd64"),
            dpkg("libssl3", "3.0.13-0ubuntu3", "amd64"),
        ];
        let current = [
            dpkg("linux-image-6.8.0-50-generic", "6.8.0-50.51", "amd64"),
            dpkg("libssl3t64", "3.0.13-0ubuntu3.4", "amd64"),
        ];
        let events = InventoryDiff::new().diff(
            &previous,
            &current,
            TS,
            TimestampPrecision::Detected,
            &PackageSourceKind::Dpkg,
        );
        assert_eq!(
            summary(&events),
            vec![
                ("dpkg:libssl3t64", updated("3.0.13-0ubuntu3")),
                ("dpkg:linux-image-6.8.0-50-generic", updated("6.8.0-45.45")),
            ]
        );
    }

    fn journal(record: PackageRecord, kind: InstallEventKind, ts: UnixMs) -> InstallEvent {
        InstallEvent {
            package: record,
            kind,
            ts_unix_ms: ts,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Dpkg,
        }
    }

    #[test]
    fn journal_pairs_respect_the_window() {
        let install = journal(
            dpkg("linux-image-6.8.0-50-generic", "6.8.0-50.51", "amd64"),
            InstallEventKind::Installed,
            TS,
        );
        let remove = journal(
            dpkg("linux-image-6.8.0-45-generic", "6.8.0-45.45", "amd64"),
            InstallEventKind::Uninstalled,
            TS + 30_000,
        );
        let unrelated = journal(dpkg("jq", "1.7", "amd64"), InstallEventKind::Installed, TS);
        let paired = InventoryDiff::pair_updates(
            vec![install.clone(), unrelated.clone(), remove.clone()],
            Some(120_000),
        );
        assert_eq!(
            summary(&paired),
            vec![
                ("dpkg:linux-image-6.8.0-50-generic", updated("6.8.0-45.45")),
                ("dpkg:jq", InstallEventKind::Installed),
            ]
        );
        assert_eq!(paired[0].ts_unix_ms, TS);

        let late = journal(remove.package, InstallEventKind::Uninstalled, TS + 600_000);
        assert_eq!(
            InventoryDiff::pair_updates(vec![install, late], Some(120_000)).len(),
            2
        );
    }

    #[test]
    fn a_same_key_reinstall_keeps_both_journal_events() {
        let remove = journal(
            dpkg("jq", "1.7", "amd64"),
            InstallEventKind::Uninstalled,
            TS,
        );
        let install = journal(
            dpkg("jq", "1.7", "amd64"),
            InstallEventKind::Installed,
            TS + 1,
        );
        assert_eq!(
            InventoryDiff::pair_updates(vec![remove, install], Some(120_000)).len(),
            2
        );
    }
}
