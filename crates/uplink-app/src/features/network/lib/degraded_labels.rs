//! Byte-count and visibility messaging derived from the collector's capabilities.

use uplink_proto::network::NetworkCapabilities;

use crate::format::UNKNOWN;

pub const BYTE_COUNTS_UNAVAILABLE_LABEL: &str =
    "Showing connections only - data amounts need the Arcane Uplink service";
pub const PARTIAL_VISIBILITY_LABEL: &str =
    "Connections from other accounts are hidden because full network monitoring is unavailable. See Troubleshooting";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkDataAvailability {
    /// Rates and byte totals may be shown; otherwise the "connections only" label replaces them.
    pub byte_counts_available: bool,
    /// Every process is attributed; otherwise some connections may be missing from the tables.
    pub all_processes_visible: bool,
    pub byte_counts_label: Option<&'static str>,
    pub visibility_label: Option<&'static str>,
}

impl NetworkDataAvailability {
    /// `None` (loading, degraded or unknown) reads as byte counts unavailable: a rate is never
    /// shown before it is known to be real.
    pub fn derive(capabilities: Option<&NetworkCapabilities>) -> Self {
        let Some(capabilities) = capabilities else {
            return Self {
                byte_counts_available: false,
                all_processes_visible: false,
                byte_counts_label: Some(BYTE_COUNTS_UNAVAILABLE_LABEL),
                visibility_label: None,
            };
        };
        Self {
            byte_counts_available: capabilities.byte_counts_available,
            all_processes_visible: capabilities.all_processes_visible,
            byte_counts_label: (!capabilities.byte_counts_available)
                .then_some(BYTE_COUNTS_UNAVAILABLE_LABEL),
            visibility_label: (!capabilities.all_processes_visible)
                .then_some(PARTIAL_VISIBILITY_LABEL),
        }
    }

    /// Formats a nullable byte or rate value; unknown stays unknown, never zero.
    pub fn format_value<T>(&self, value: Option<T>, format: impl FnOnce(T) -> String) -> String {
        match value {
            Some(value) if self.byte_counts_available => format(value),
            _ => UNKNOWN.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::network::CollectionMode;

    use super::*;

    fn capabilities() -> NetworkCapabilities {
        NetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: true,
            all_processes_visible: true,
            dns_names_available: true,
            service_attribution_available: true,
            events_lost: 0,
            degraded_reason: None,
            geoip: Default::default(),
        }
    }

    #[test]
    fn shows_no_labels_when_capabilities_report_full_visibility() {
        let a = NetworkDataAvailability::derive(Some(&capabilities()));
        assert_eq!(
            a,
            NetworkDataAvailability {
                byte_counts_available: true,
                all_processes_visible: true,
                byte_counts_label: None,
                visibility_label: None,
            }
        );
    }

    #[test]
    fn labels_unavailable_byte_counts() {
        let caps = NetworkCapabilities {
            mode: CollectionMode::ConnectionsOnly,
            byte_counts_available: false,
            ..capabilities()
        };
        let a = NetworkDataAvailability::derive(Some(&caps));
        assert!(!a.byte_counts_available);
        assert_eq!(a.byte_counts_label, Some(BYTE_COUNTS_UNAVAILABLE_LABEL));
    }

    #[test]
    fn labels_partial_visibility() {
        let caps = NetworkCapabilities {
            all_processes_visible: false,
            ..capabilities()
        };
        let a = NetworkDataAvailability::derive(Some(&caps));
        assert!(!a.all_processes_visible);
        assert_eq!(a.visibility_label, Some(PARTIAL_VISIBILITY_LABEL));
    }

    #[test]
    fn unknown_capabilities_read_as_byte_counts_unavailable() {
        let a = NetworkDataAvailability::derive(None);
        assert!(!a.byte_counts_available);
        assert_eq!(a.byte_counts_label, Some(BYTE_COUNTS_UNAVAILABLE_LABEL));
    }

    #[test]
    fn formats_known_values_only_when_byte_counts_are_available() {
        let available = NetworkDataAvailability::derive(Some(&capabilities()));
        let unavailable = NetworkDataAvailability::derive(Some(&NetworkCapabilities {
            byte_counts_available: false,
            ..capabilities()
        }));
        let fmt = |v: u64| format!("{v}B");
        assert_eq!(available.format_value(Some(2048), fmt), "2048B");
        assert_eq!(available.format_value(None, fmt), "unknown");
        assert_eq!(unavailable.format_value(Some(2048), fmt), "unknown");
    }
}
