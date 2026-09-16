//! [`InventoryDiff`]: turns two inventory snapshots into deduplicated
//! install/update/uninstall events, and merges multi-source attribution into
//! one logical record per [`PackageKey`].

use std::collections::BTreeMap;

use uplink_proto::installs::{
    InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
    TimestampPrecision,
};
use uplink_proto::query::UnixMs;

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
    /// - The first record seen for a key is primary (put the authoritative
    ///   source first, e.g. registry before winget).
    /// - Later records add their `source`/`attributions` to the primary's
    ///   `attributions`, fill missing optional fields and missing `extra`
    ///   keys, and make the record visible if any of them is visible.
    /// - A managed record is never merged with an unmanaged one: the managed
    ///   record wins the key and the unmanaged one is discarded, so heuristic
    ///   sources (AppImage) can never alter a managed identity.
    ///
    /// Output is sorted by key.
    pub fn merge(records: impl IntoIterator<Item = PackageRecord>) -> Vec<PackageRecord> {
        let mut merged: BTreeMap<PackageKey, PackageRecord> = BTreeMap::new();
        for record in records {
            match merged.get_mut(&record.key) {
                None => {
                    merged.insert(record.key.clone(), record);
                }
                Some(primary) if primary.managed != record.managed => {
                    if record.managed {
                        *primary = record;
                    }
                }
                Some(primary) => absorb(primary, record),
            }
        }
        merged
            .into_values()
            .map(|mut record| {
                let primary = record.source.clone();
                record.attributions.retain(|kind| *kind != primary);
                record.attributions.sort();
                record.attributions.dedup();
                record
            })
            .collect()
    }

    /// Events turning `previous` into `current`, sorted by key:
    ///
    /// - key only in `current` -> `Installed` (record = current)
    /// - key only in `previous` -> `Uninstalled` (record = previous)
    /// - `version` changed -> `Updated { from_version }` (record = current)
    /// - metadata-only changes -> no event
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
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some((old, _)), Some((new, _))) => old.cmp(new),
            };
            match order {
                std::cmp::Ordering::Less => {
                    let (_, old) = previous.next().expect("peeked");
                    events.push(event(old, InstallEventKind::Uninstalled));
                }
                std::cmp::Ordering::Greater => {
                    let (_, new) = current.next().expect("peeked");
                    events.push(event(new, InstallEventKind::Installed));
                }
                std::cmp::Ordering::Equal => {
                    let (_, old) = previous.next().expect("peeked");
                    let (_, new) = current.next().expect("peeked");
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
        events
    }

    fn index(&self, records: &[PackageRecord]) -> BTreeMap<PackageKey, PackageRecord> {
        Self::merge(records.iter().cloned())
            .into_iter()
            .filter(|record| self.include_hidden || !record.hidden)
            .map(|record| (record.key.clone(), record))
            .collect()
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
    for (key, value) in other.extra {
        primary.extra.entry(key).or_insert(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: UnixMs = 1_700_000_000_000;

    fn pkg(key: &str, version: Option<&str>, source: PackageSourceKind) -> PackageRecord {
        let mut record = PackageRecord::new(PackageKey(key.into()), key, source);
        record.version = version.map(str::to_string);
        record
    }

    fn registry(key: &str, version: &str) -> PackageRecord {
        pkg(key, Some(version), PackageSourceKind::WindowsRegistry)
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

    #[test]
    fn detects_install_update_uninstall_in_key_order() {
        let previous = [registry("a", "1"), registry("b", "1"), registry("c", "1")];
        let current = [registry("b", "2"), registry("c", "1"), registry("d", "1")];
        let events = diff(&previous, &current);
        let summary: Vec<_> = events
            .iter()
            .map(|e| (e.package.key.0.as_str(), e.kind.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("a", InstallEventKind::Uninstalled),
                (
                    "b",
                    InstallEventKind::Updated {
                        from_version: Some("1".into())
                    }
                ),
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
}
