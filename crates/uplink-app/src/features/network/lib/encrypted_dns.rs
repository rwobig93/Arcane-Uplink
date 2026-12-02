//! Host cell labelling for endpoints without a DNS record.

use uplink_proto::network::{HostSource, RemoteEndpoint};

pub const ENCRYPTED_DNS_LABEL: &str = "name hidden (encrypted DNS)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostLabel {
    pub text: String,
    /// The destination has no DNS record; render `text` as a badge rather than a blank cell.
    pub encrypted: bool,
}

/// `HostSource::None` means no DNS record was observed (for example DoH/DoT bypassing
/// visibility), which is shown explicitly instead of an empty cell.
pub fn host_label(endpoint: &RemoteEndpoint) -> HostLabel {
    host_label_of(endpoint.host.as_deref(), endpoint.host_source)
}

pub fn host_label_of(host: Option<&str>, source: HostSource) -> HostLabel {
    match host {
        Some(host) if source != HostSource::None && !host.is_empty() => HostLabel {
            text: host.to_owned(),
            encrypted: false,
        },
        _ => HostLabel {
            text: ENCRYPTED_DNS_LABEL.to_owned(),
            encrypted: true,
        },
    }
}

/// Short qualifier for where a resolved host name came from.
pub fn host_source_label(source: HostSource) -> &'static str {
    match source {
        HostSource::ReverseDns => "found by reverse DNS",
        _ => "from DNS",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_the_observed_dns_host_as_is() {
        assert_eq!(
            host_label_of(Some("example.com"), HostSource::DnsObserved),
            HostLabel {
                text: "example.com".into(),
                encrypted: false
            }
        );
    }

    #[test]
    fn returns_the_reverse_dns_host_as_is() {
        assert_eq!(
            host_label_of(Some("host.example.net"), HostSource::ReverseDns),
            HostLabel {
                text: "host.example.net".into(),
                encrypted: false
            }
        );
    }

    #[test]
    fn badges_as_encrypted_dns_when_host_source_is_none() {
        assert_eq!(
            host_label_of(None, HostSource::None),
            HostLabel {
                text: ENCRYPTED_DNS_LABEL.into(),
                encrypted: true
            }
        );
    }

    #[test]
    fn badges_rather_than_blank_when_host_is_present_with_source_none() {
        assert!(host_label_of(Some("should-not-render"), HostSource::None).encrypted);
    }
}
