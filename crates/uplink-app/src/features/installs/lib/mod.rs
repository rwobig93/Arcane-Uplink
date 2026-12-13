//! Pure installs logic: labels, filtering, bucketing, grouping and export row shaping.

pub mod buckets;
pub mod calendar;
pub mod distinct_sources;
pub mod inventory_export;
pub mod inventory_filter;
pub mod likely_cause;
pub mod menus;
pub mod package_fields;
pub mod precision;
pub mod reliability_actions;
pub mod reliability_export;
pub mod reliability_labels;
pub mod reliability_lookup;
pub mod scope;
pub mod size;
pub mod source_labels;
pub mod timeline;
pub mod timeline_export;

#[cfg(test)]
pub(crate) mod fixtures;
