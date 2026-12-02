use std::collections::BTreeMap;

use uplink_proto::installs::{PackageRecord, PackageSourceKind};

use super::source_labels::{source_key, source_label};

/// Distinct source kinds present in `records`, ordered alphabetically by label. Zero records give
/// zero options: it never falls back to the full known list.
pub fn distinct_source_kinds<'a>(
    records: impl IntoIterator<Item = &'a PackageRecord>,
) -> Vec<PackageSourceKind> {
    let mut by_key: BTreeMap<String, PackageSourceKind> = BTreeMap::new();
    for record in records {
        by_key
            .entry(source_key(&record.source))
            .or_insert_with(|| record.source.clone());
    }
    let mut kinds: Vec<_> = by_key.into_values().collect();
    kinds.sort_by_cached_key(|kind| {
        let label = source_label(kind);
        (label.to_lowercase(), label.to_owned())
    });
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::package;

    fn record(source: PackageSourceKind) -> PackageRecord {
        PackageRecord {
            source,
            ..package("pkg")
        }
    }

    #[test]
    fn no_records_give_no_options() {
        assert!(distinct_source_kinds([]).is_empty());
    }

    #[test]
    fn dedupes_and_orders_alphabetically_by_label() {
        let records = [
            record(PackageSourceKind::Winget),
            record(PackageSourceKind::Dpkg),
            record(PackageSourceKind::Winget),
            record(PackageSourceKind::Flatpak),
        ];
        assert_eq!(
            distinct_source_kinds(&records),
            vec![
                PackageSourceKind::Dpkg,
                PackageSourceKind::Flatpak,
                PackageSourceKind::Winget
            ]
        );
    }

    #[test]
    fn keeps_distinct_other_variants_separate() {
        let records = [
            record(PackageSourceKind::Other("CustomStoreA".into())),
            record(PackageSourceKind::Other("CustomStoreB".into())),
            record(PackageSourceKind::Other("CustomStoreA".into())),
        ];
        let result = distinct_source_kinds(&records);
        assert_eq!(result.len(), 2);
        assert!(result.contains(&PackageSourceKind::Other("CustomStoreA".into())));
        assert!(result.contains(&PackageSourceKind::Other("CustomStoreB".into())));
    }
}
