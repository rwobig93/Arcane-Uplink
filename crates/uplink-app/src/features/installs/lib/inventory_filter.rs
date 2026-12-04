use std::collections::HashSet;

use uplink_proto::installs::{PackageRecord, PackageSourceKind};

use super::source_labels::source_key;

/// Inclusive install-date bounds in unix ms; `None` is unbounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InventoryDateRange {
    pub start: Option<i64>,
    pub end: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InventoryFilters {
    /// Matched case-insensitively against name, publisher and version.
    pub search: String,
    /// Empty means every source.
    pub sources: Vec<PackageSourceKind>,
    pub date_range: InventoryDateRange,
}

/// The install date and whether it is only the first time the agent noticed the package, used when
/// no install date is known.
pub fn effective_install_date(record: &PackageRecord) -> Option<(i64, bool)> {
    record
        .installed_at_unix_ms
        .map(|ms| (ms, false))
        .or_else(|| record.first_noticed_unix_ms.map(|ms| (ms, true)))
}

impl InventoryFilters {
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }
}

/// Applies the search, source and date filters. Dates fall back to the first-noticed time; a record
/// with neither is excluded as soon as any date bound is set, since an unknown date cannot be
/// judged to fall inside a range.
pub fn filter_inventory<'a>(
    records: &'a [PackageRecord],
    filters: &InventoryFilters,
) -> Vec<&'a PackageRecord> {
    let search = filters.search.trim().to_lowercase();
    let source_keys: Option<HashSet<String>> =
        (!filters.sources.is_empty()).then(|| filters.sources.iter().map(source_key).collect());
    let range = filters.date_range;
    let has_date_bound = range.start.is_some() || range.end.is_some();

    records
        .iter()
        .filter(|record| {
            if let Some(keys) = &source_keys {
                if !keys.contains(&source_key(&record.source)) {
                    return false;
                }
            }
            if !search.is_empty() {
                let haystack = format!(
                    "{} {} {}",
                    record.name,
                    record.publisher.as_deref().unwrap_or(""),
                    record.version.as_deref().unwrap_or("")
                )
                .to_lowercase();
                if !haystack.contains(&search) {
                    return false;
                }
            }
            if has_date_bound {
                let Some((installed, _)) = effective_install_date(record) else {
                    return false;
                };
                if range.start.is_some_and(|start| installed < start)
                    || range.end.is_some_and(|end| installed > end)
                {
                    return false;
                }
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::installs::lib::fixtures::package;

    fn record(key: &str, name: &str, publisher: &str, source: PackageSourceKind) -> PackageRecord {
        PackageRecord {
            key: uplink_proto::installs::PackageKey(key.into()),
            name: name.into(),
            publisher: Some(publisher.into()),
            source,
            ..package(name)
        }
    }

    fn keys(result: &[&PackageRecord]) -> Vec<String> {
        result.iter().map(|r| r.key.0.clone()).collect()
    }

    fn sample() -> Vec<PackageRecord> {
        vec![
            record("a", "Alpha Editor", "Acme", PackageSourceKind::Winget),
            record("b", "Beta Tool", "Contoso", PackageSourceKind::Dpkg),
            record("c", "Gamma Suite", "Acme", PackageSourceKind::Flatpak),
        ]
    }

    fn with(search: &str, sources: Vec<PackageSourceKind>) -> InventoryFilters {
        InventoryFilters {
            search: search.into(),
            sources,
            ..Default::default()
        }
    }

    #[test]
    fn empty_filters_return_everything() {
        let records = sample();
        assert_eq!(
            filter_inventory(&records, &InventoryFilters::default()).len(),
            3
        );
    }

    #[test]
    fn searches_case_insensitively_across_fields() {
        let records = sample();
        assert_eq!(filter_inventory(&records, &with("acme", vec![])).len(), 2);
        assert_eq!(
            keys(&filter_inventory(&records, &with("beta", vec![]))),
            ["b"]
        );
    }

    #[test]
    fn filters_by_a_single_source() {
        let records = sample();
        let result = filter_inventory(&records, &with("", vec![PackageSourceKind::Flatpak]));
        assert_eq!(keys(&result), ["c"]);
    }

    #[test]
    fn multiple_sources_are_a_union() {
        let records = sample();
        let result = filter_inventory(
            &records,
            &with(
                "",
                vec![PackageSourceKind::Winget, PackageSourceKind::Flatpak],
            ),
        );
        assert_eq!(keys(&result), ["a", "c"]);
    }

    #[test]
    fn combines_search_and_source() {
        let records = sample();
        let result = filter_inventory(&records, &with("acme", vec![PackageSourceKind::Flatpak]));
        assert_eq!(keys(&result), ["c"]);
    }

    mod date_range {
        use super::*;

        fn dated() -> Vec<PackageRecord> {
            [
                ("old", Some(1_000)),
                ("mid", Some(5_000)),
                ("new", Some(9_000)),
                ("unknown-date", None),
            ]
            .into_iter()
            .map(|(name, at)| PackageRecord {
                installed_at_unix_ms: at,
                ..record(name, name, "Acme", PackageSourceKind::Dpkg)
            })
            .collect()
        }

        fn range(start: Option<i64>, end: Option<i64>) -> InventoryFilters {
            InventoryFilters {
                date_range: InventoryDateRange { start, end },
                ..Default::default()
            }
        }

        #[test]
        fn no_bound_keeps_unknown_dates() {
            let records = dated();
            assert_eq!(
                filter_inventory(&records, &InventoryFilters::default()).len(),
                4
            );
        }

        #[test]
        fn excludes_before_start() {
            let records = dated();
            let result = filter_inventory(&records, &range(Some(4_000), None));
            assert_eq!(keys(&result), ["mid", "new"]);
        }

        #[test]
        fn excludes_after_end() {
            let records = dated();
            let result = filter_inventory(&records, &range(None, Some(6_000)));
            assert_eq!(keys(&result), ["old", "mid"]);
        }

        #[test]
        fn first_noticed_stands_in_for_a_missing_install_date() {
            let records = vec![
                PackageRecord {
                    first_noticed_unix_ms: Some(5_000),
                    ..record("noticed", "noticed", "Acme", PackageSourceKind::Dpkg)
                },
                PackageRecord {
                    installed_at_unix_ms: Some(100),
                    first_noticed_unix_ms: Some(5_000),
                    ..record("dated", "dated", "Acme", PackageSourceKind::Dpkg)
                },
            ];
            let result = filter_inventory(&records, &range(Some(4_000), Some(6_000)));
            assert_eq!(keys(&result), ["noticed"]);
        }

        #[test]
        fn unknown_dates_are_excluded_once_any_bound_is_set() {
            let records = dated();
            let result = filter_inventory(&records, &range(Some(0), Some(10_000)));
            assert!(!keys(&result).contains(&"unknown-date".to_owned()));
        }
    }
}
