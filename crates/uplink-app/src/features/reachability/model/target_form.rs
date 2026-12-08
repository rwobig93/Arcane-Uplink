//! Form-shaped mirror of `Target`: flat, string inputs the target editor binds to.
//!
//! `ipv4`/`ipv6` are two independent toggles even though the wire `AddressFamily` is one enum;
//! [`to_target_family`] and the reverse mapping are lossy (`Prefer*` collapses to both selected).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use uplink_proto::reachability::{
    AddressFamily, ProbeModes, ProbeProtocol, ProbeThresholds, Target, TraceStrategy,
};

use super::check_form::CheckFormValues;
use super::field_errors::FieldErrors;
use super::limits::ProbeBounds;
use crate::kit::last_updated::now_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolKind {
    #[default]
    Icmp,
    Tcp,
    Udp,
}

impl ProtocolKind {
    pub const ALL: [Self; 3] = [Self::Icmp, Self::Tcp, Self::Udp];

    pub fn label(self) -> &'static str {
        match self {
            Self::Icmp => "ICMP",
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
        }
    }

    pub fn of(protocol: ProbeProtocol) -> Self {
        match protocol {
            ProbeProtocol::Icmp => Self::Icmp,
            ProbeProtocol::Tcp { .. } => Self::Tcp,
            ProbeProtocol::Udp { .. } => Self::Udp,
        }
    }

    /// Whether the active probe modes can run this protocol; unknown modes allow everything.
    pub fn is_available(self, modes: Option<&ProbeModes>) -> bool {
        match (self, modes) {
            (_, None) | (Self::Icmp, _) => true,
            (Self::Tcp, Some(m)) => m.tcp,
            (Self::Udp, Some(m)) => m.udp,
        }
    }
}

impl fmt::Display for ProtocolKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetField {
    Name,
    Host,
    Protocol,
    Port,
    Ipv4,
    PingIntervalSecs,
    TraceIntervalSecs,
    PingCount,
    TimeoutMs,
    MaxHops,
    ConsecutiveFailures,
    LatencyMs,
    LossPct,
    Check,
}

impl TargetField {
    /// Fields that configure only the plain ping and route probe, hidden for a service check.
    pub fn is_probe_only(self) -> bool {
        matches!(
            self,
            Self::Protocol
                | Self::Port
                | Self::Ipv4
                | Self::TraceIntervalSecs
                | Self::PingCount
                | Self::MaxHops
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFormValues {
    pub id: Option<String>,
    pub name: String,
    pub host: String,
    pub protocol: ProtocolKind,
    pub port: String,
    pub ipv4: bool,
    pub ipv6: bool,
    pub strategy: TraceStrategy,
    pub ping_interval_secs: String,
    pub trace_interval_secs: String,
    pub ping_count: String,
    pub timeout_ms: String,
    pub max_hops: String,
    pub consecutive_failures: String,
    pub latency_ms: String,
    pub loss_pct: String,
    pub enabled: bool,
    /// `CheckKindId::None` leaves the target probe-only.
    pub check: CheckFormValues,
}

impl Default for TargetFormValues {
    fn default() -> Self {
        Self::empty()
    }
}

impl TargetFormValues {
    pub fn empty() -> Self {
        Self {
            id: None,
            name: String::new(),
            host: String::new(),
            protocol: ProtocolKind::Icmp,
            port: String::new(),
            ipv4: true,
            ipv6: false,
            strategy: TraceStrategy::Classic,
            ping_interval_secs: "60".into(),
            trace_interval_secs: "300".into(),
            ping_count: "10".into(),
            timeout_ms: "1000".into(),
            max_hops: "30".into(),
            consecutive_failures: "3".into(),
            latency_ms: String::new(),
            loss_pct: String::new(),
            enabled: true,
            check: CheckFormValues::empty(),
        }
    }

    pub fn from_target(target: &Target) -> Self {
        let (ipv4, ipv6) = from_target_family(target.family);
        let port = match target.protocol {
            ProbeProtocol::Icmp => String::new(),
            ProbeProtocol::Tcp { port } | ProbeProtocol::Udp { port } => port.to_string(),
        };
        Self {
            id: Some(target.id.clone()),
            name: target.name.clone(),
            host: target.host.clone(),
            protocol: ProtocolKind::of(target.protocol),
            port,
            ipv4,
            ipv6,
            strategy: target.strategy,
            ping_interval_secs: target.ping_interval_secs.to_string(),
            trace_interval_secs: target.trace_interval_secs.to_string(),
            ping_count: target.ping_count.to_string(),
            timeout_ms: target.timeout_ms.to_string(),
            max_hops: target.max_hops.to_string(),
            consecutive_failures: target.thresholds.consecutive_failures.to_string(),
            latency_ms: target
                .thresholds
                .latency_ms
                .map(format_number)
                .unwrap_or_default(),
            loss_pct: target
                .thresholds
                .loss_pct
                .map(format_number)
                .unwrap_or_default(),
            enabled: target.enabled,
            check: CheckFormValues::from_check(target.check.as_ref()),
        }
    }

    pub fn is_new(&self) -> bool {
        self.id.is_none()
    }

    /// Validation against the shipped probe bounds.
    pub fn validate(&self, probe_modes: Option<&ProbeModes>) -> FieldErrors<TargetField> {
        self.validate_with(probe_modes, &ProbeBounds::DEFAULT)
    }

    /// Host/IP syntax, port range (TCP/UDP only), the agent's probe bounds, at least one address
    /// family, and a protocol the active capabilities can actually probe (degraded mode is ICMP
    /// only) rather than accepting a silently failing target.
    ///
    /// Fields only the plain probe uses are ignored once a service check is chosen, because the
    /// form hides them.
    pub fn validate_with(
        &self,
        probe_modes: Option<&ProbeModes>,
        bounds: &ProbeBounds,
    ) -> FieldErrors<TargetField> {
        let all = self.raw_errors(probe_modes, bounds);
        if self.check.kind.uses_probe_fields() {
            return all;
        }
        let mut kept = FieldErrors::default();
        for (field, message) in all.iter().filter(|(f, _)| !f.is_probe_only()) {
            kept.set(field, message);
        }
        kept
    }

    fn raw_errors(
        &self,
        probe_modes: Option<&ProbeModes>,
        bounds: &ProbeBounds,
    ) -> FieldErrors<TargetField> {
        let mut errors = FieldErrors::default();

        if self.name.trim().is_empty() {
            errors.set(TargetField::Name, "Name is required.");
        }

        let host = self.host.trim();
        if host.is_empty() {
            errors.set(TargetField::Host, "Host is required.");
        } else if !is_host(host) {
            errors.set(TargetField::Host, "Host must be a hostname or IP address.");
        }

        if self.protocol != ProtocolKind::Icmp
            && !parse_u32(self.port.trim()).is_some_and(|p| (1..=65_535).contains(&p))
        {
            errors.set(TargetField::Port, "Port must be a number from 1 to 65535.");
        }
        if !self.protocol.is_available(probe_modes) {
            errors.set(
                TargetField::Protocol,
                format!(
                    "{} probing is unavailable - ICMP only in this mode",
                    self.protocol.label()
                ),
            );
        }

        if !self.ipv4 && !self.ipv6 {
            errors.set(TargetField::Ipv4, "Turn on IPv4, IPv6 or both.");
        }

        let interval = bounds.min_interval_secs..=bounds.max_interval_secs;
        if !parse_u32(&self.ping_interval_secs).is_some_and(|v| interval.contains(&v)) {
            errors.set(
                TargetField::PingIntervalSecs,
                format!(
                    "Check interval must be between {} and {} seconds.",
                    interval.start(),
                    interval.end()
                ),
            );
        }
        if !parse_u32(&self.trace_interval_secs).is_some_and(|v| interval.contains(&v)) {
            errors.set(
                TargetField::TraceIntervalSecs,
                format!(
                    "Route check interval must be between {} and {} seconds.",
                    interval.start(),
                    interval.end()
                ),
            );
        }
        if !parse_u32(&self.ping_count).is_some_and(|v| (1..=bounds.max_ping_count).contains(&v)) {
            errors.set(
                TargetField::PingCount,
                format!(
                    "Pings per check must be between 1 and {}.",
                    bounds.max_ping_count
                ),
            );
        }
        let timeout = bounds.min_timeout_ms..=bounds.max_timeout_ms;
        if !parse_u32(&self.timeout_ms).is_some_and(|v| timeout.contains(&v)) {
            errors.set(
                TargetField::TimeoutMs,
                format!(
                    "Reply wait must be between {} and {} ms.",
                    timeout.start(),
                    timeout.end()
                ),
            );
        }
        if !parse_u32(&self.max_hops).is_some_and(|v| (1..=u32::from(bounds.max_hops)).contains(&v))
        {
            errors.set(
                TargetField::MaxHops,
                format!("Maximum hops must be between 1 and {}.", bounds.max_hops),
            );
        }
        if !parse_u32(&self.consecutive_failures).is_some_and(|v| v >= 1) {
            errors.set(
                TargetField::ConsecutiveFailures,
                "Failed checks before alert must be at least 1.",
            );
        }
        let latency = self.latency_ms.trim();
        if !latency.is_empty() && !parse_u32(latency).is_some_and(|v| v > 0) {
            errors.set(
                TargetField::LatencyMs,
                "Latency limit must be a whole number of milliseconds above 0.",
            );
        }
        let loss = self.loss_pct.trim();
        if !loss.is_empty()
            && !loss
                .parse::<f64>()
                .is_ok_and(|v| v.is_finite() && v > 0.0 && v <= 100.0)
        {
            errors.set(
                TargetField::LossPct,
                "Packet loss limit must be a percentage above 0 and up to 100.",
            );
        }

        // Shallow service-check problems surface on the same form; the agent parses every
        // condition and is the authority.
        if let Some(message) = self.check.validate().first() {
            errors.set(TargetField::Check, message);
        }
        errors
    }

    /// The wire target. Only meaningful once [`Self::validate`] is clean; unparsable numbers
    /// become 0, which the agent refuses rather than adjusts.
    pub fn to_target(&self) -> Target {
        if self.check.kind.uses_probe_fields() {
            self.build_target()
        } else {
            self.with_valid_probe_fields().build_target()
        }
    }

    fn build_target(&self) -> Target {
        let port = self.port.trim().parse::<u16>().unwrap_or(0);
        let protocol = match self.protocol {
            ProtocolKind::Icmp => ProbeProtocol::Icmp,
            ProtocolKind::Tcp => ProbeProtocol::Tcp { port },
            ProtocolKind::Udp => ProbeProtocol::Udp { port },
        };
        let optional = |text: &str| {
            let text = text.trim();
            (!text.is_empty()).then(|| text.parse::<f64>().unwrap_or(0.0))
        };
        Target {
            id: self.id.clone().unwrap_or_else(new_target_id),
            name: self.name.trim().to_owned(),
            host: self.host.trim().to_owned(),
            protocol,
            family: to_target_family(self.ipv4, self.ipv6),
            strategy: self.strategy,
            ping_interval_secs: parse_u32(&self.ping_interval_secs).unwrap_or(0),
            trace_interval_secs: parse_u32(&self.trace_interval_secs).unwrap_or(0),
            ping_count: parse_u32(&self.ping_count).unwrap_or(0),
            timeout_ms: parse_u32(&self.timeout_ms).unwrap_or(0),
            max_hops: self.max_hops.parse::<u8>().unwrap_or(0),
            thresholds: ProbeThresholds {
                consecutive_failures: parse_u32(&self.consecutive_failures).unwrap_or(0),
                latency_ms: optional(&self.latency_ms),
                loss_pct: optional(&self.loss_pct),
            },
            enabled: self.enabled,
            check: self.check.to_service_check(),
        }
    }
}

impl TargetFormValues {
    /// A copy whose hidden probe-only fields hold the defaults wherever the typed value is
    /// invalid, so a service-check target never reaches the agent with a value the user could
    /// not see or fix. Valid values stay as typed.
    fn with_valid_probe_fields(&self) -> Self {
        let defaults = Self::empty();
        let errors = self.raw_errors(None, &ProbeBounds::DEFAULT);
        let bad = |field| errors.get(field).is_some();
        let mut values = self.clone();
        if bad(TargetField::Protocol) || bad(TargetField::Port) {
            values.protocol = defaults.protocol;
            values.port = defaults.port;
        }
        if bad(TargetField::Ipv4) {
            values.ipv4 = defaults.ipv4;
            values.ipv6 = defaults.ipv6;
        }
        if bad(TargetField::TraceIntervalSecs) {
            values.trace_interval_secs = defaults.trace_interval_secs;
        }
        if bad(TargetField::PingCount) {
            values.ping_count = defaults.ping_count;
        }
        if bad(TargetField::MaxHops) {
            values.max_hops = defaults.max_hops;
        }
        values
    }
}

/// Both selected is `Any`; only one is that family's `*Only`. Neither is a validation error.
pub fn to_target_family(ipv4: bool, ipv6: bool) -> AddressFamily {
    match (ipv4, ipv6) {
        (true, true) => AddressFamily::Any,
        (false, true) => AddressFamily::V6Only,
        _ => AddressFamily::V4Only,
    }
}

fn from_target_family(family: AddressFamily) -> (bool, bool) {
    match family {
        AddressFamily::V6Only => (false, true),
        AddressFamily::V4Only => (true, false),
        AddressFamily::PreferV6 | AddressFamily::PreferV4 | AddressFamily::Any => (true, true),
    }
}

/// Digits only, as typed; anything else (signs, spaces, decimals, overflow) is not a number.
fn parse_u32(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Letters and digits at both ends, letters, digits, `-`, `.` and `:` in between.
fn is_host(host: &str) -> bool {
    let bytes = host.as_bytes();
    let (Some(first), Some(last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && last.is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'))
}

fn format_number(value: f64) -> String {
    value.to_string()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// A fresh id for a target created in this app.
pub fn new_target_id() -> String {
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        "target-{:x}-{:x}-{sequence:x}",
        now_ms(),
        std::process::id()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes() -> ProbeModes {
        ProbeModes::FULL
    }

    fn valid() -> TargetFormValues {
        TargetFormValues {
            name: "Example".into(),
            host: "example.com".into(),
            ..TargetFormValues::empty()
        }
    }

    fn error(values: &TargetFormValues, field: TargetField) -> Option<String> {
        values
            .validate(Some(&modes()))
            .get(field)
            .map(str::to_owned)
    }

    #[test]
    fn accepts_a_fully_valid_icmp_target() {
        assert!(valid().validate(Some(&modes())).is_empty());
    }

    #[test]
    fn requires_a_host() {
        let values = TargetFormValues {
            host: String::new(),
            ..valid()
        };
        assert!(error(&values, TargetField::Host).is_some());
    }

    #[test]
    fn rejects_an_invalid_host_syntax() {
        let values = TargetFormValues {
            host: "not a host!!".into(),
            ..valid()
        };
        assert!(error(&values, TargetField::Host).is_some());
    }

    #[test]
    fn accepts_a_valid_ipv4_literal_as_host() {
        let values = TargetFormValues {
            host: "192.168.1.1".into(),
            ..valid()
        };
        assert!(error(&values, TargetField::Host).is_none());
    }

    #[test]
    fn requires_a_port_in_range_for_tcp() {
        let too_high = TargetFormValues {
            protocol: ProtocolKind::Tcp,
            port: "70000".into(),
            ..valid()
        };
        assert!(error(&too_high, TargetField::Port).is_some());
        let ok = TargetFormValues {
            port: "443".into(),
            ..too_high
        };
        assert!(error(&ok, TargetField::Port).is_none());
    }

    #[test]
    fn does_not_require_a_port_for_icmp() {
        let values = TargetFormValues {
            protocol: ProtocolKind::Icmp,
            port: String::new(),
            ..valid()
        };
        assert!(error(&values, TargetField::Port).is_none());
    }

    #[test]
    fn rejects_tcp_when_the_active_capabilities_cannot_probe_it() {
        let values = TargetFormValues {
            protocol: ProtocolKind::Tcp,
            port: "443".into(),
            ..valid()
        };
        let degraded = ProbeModes {
            tcp: false,
            ..modes()
        };
        assert!(values
            .validate(Some(&degraded))
            .get(TargetField::Protocol)
            .is_some());
    }

    #[test]
    fn rejects_udp_when_the_active_capabilities_cannot_probe_it() {
        let values = TargetFormValues {
            protocol: ProtocolKind::Udp,
            port: "53".into(),
            ..valid()
        };
        let degraded = ProbeModes {
            udp: false,
            ..modes()
        };
        assert!(values
            .validate(Some(&degraded))
            .get(TargetField::Protocol)
            .is_some());
    }

    #[test]
    fn allows_tcp_and_udp_when_capabilities_are_unknown() {
        let values = TargetFormValues {
            protocol: ProtocolKind::Tcp,
            port: "443".into(),
            ..valid()
        };
        assert!(values.validate(None).get(TargetField::Protocol).is_none());
    }

    #[test]
    fn requires_at_least_one_address_family() {
        let values = TargetFormValues {
            ipv4: false,
            ipv6: false,
            ..valid()
        };
        assert!(error(&values, TargetField::Ipv4).is_some());
    }

    #[test]
    fn accepts_ipv6_only() {
        let values = TargetFormValues {
            ipv4: false,
            ipv6: true,
            ..valid()
        };
        assert!(error(&values, TargetField::Ipv4).is_none());
    }

    #[test]
    fn enforces_a_minimum_ping_interval() {
        let values = TargetFormValues {
            ping_interval_secs: "1".into(),
            ..valid()
        };
        assert!(error(&values, TargetField::PingIntervalSecs).is_some());
    }

    #[test]
    fn enforces_a_minimum_trace_interval() {
        let values = TargetFormValues {
            trace_interval_secs: "1".into(),
            ..valid()
        };
        assert!(error(&values, TargetField::TraceIntervalSecs).is_some());
    }

    #[test]
    fn rejects_a_non_numeric_interval() {
        let values = TargetFormValues {
            ping_interval_secs: "abc".into(),
            ..valid()
        };
        assert!(error(&values, TargetField::PingIntervalSecs).is_some());
    }

    #[test]
    fn requires_a_name() {
        let values = TargetFormValues {
            name: String::new(),
            ..valid()
        };
        assert!(error(&values, TargetField::Name).is_some());
    }

    #[test]
    fn allows_empty_optional_latency_and_loss_thresholds() {
        let values = TargetFormValues {
            latency_ms: String::new(),
            loss_pct: String::new(),
            ..valid()
        };
        assert!(error(&values, TargetField::LatencyMs).is_none());
        assert!(error(&values, TargetField::LossPct).is_none());
    }

    #[test]
    fn rejects_an_out_of_range_loss_threshold() {
        let values = TargetFormValues {
            loss_pct: "150".into(),
            ..valid()
        };
        assert!(error(&values, TargetField::LossPct).is_some());
    }

    #[test]
    fn refuses_values_outside_the_agent_probe_bounds_instead_of_clamping() {
        let bounds = ProbeBounds::DEFAULT;
        let over = |field: TargetField, edit: fn(&mut TargetFormValues, String), value: u64| {
            let mut values = valid();
            edit(&mut values, value.to_string());
            values.validate(None).get(field).is_some()
        };
        let max_interval = u64::from(bounds.max_interval_secs);
        assert!(over(
            TargetField::PingIntervalSecs,
            |v, s| v.ping_interval_secs = s,
            max_interval + 1
        ));
        assert!(!over(
            TargetField::PingIntervalSecs,
            |v, s| v.ping_interval_secs = s,
            max_interval
        ));
        assert!(over(
            TargetField::TimeoutMs,
            |v, s| v.timeout_ms = s,
            u64::from(bounds.max_timeout_ms) + 1
        ));
        assert!(over(
            TargetField::TimeoutMs,
            |v, s| v.timeout_ms = s,
            u64::from(bounds.min_timeout_ms) - 1
        ));
        assert!(over(
            TargetField::PingCount,
            |v, s| v.ping_count = s,
            u64::from(bounds.max_ping_count) + 1
        ));
        assert!(over(
            TargetField::MaxHops,
            |v, s| v.max_hops = s,
            u64::from(bounds.max_hops) + 1
        ));
        // The typed value is never rewritten to fit.
        let mut values = valid();
        values.ping_count = "500".into();
        let _ = values.validate(None);
        assert_eq!(values.ping_count, "500");
    }

    #[test]
    fn a_check_error_surfaces_on_the_target_form() {
        let mut values = valid();
        values
            .check
            .select_kind(super::super::check_form::CheckKindId::TcpPort);
        assert_eq!(
            error(&values, TargetField::Check).as_deref(),
            Some("Port must be a number from 1 to 65535.")
        );
    }

    fn with_hidden_garbage(kind: super::super::check_form::CheckKindId) -> TargetFormValues {
        let mut values = TargetFormValues {
            protocol: ProtocolKind::Tcp,
            port: "nope".into(),
            ipv4: false,
            ipv6: false,
            trace_interval_secs: "x".into(),
            ping_count: "0".into(),
            max_hops: "999".into(),
            ..valid()
        };
        values.check.kind = kind;
        values.check.port = "443".into();
        values.check.url = "https://example.com".into();
        values.check.conditions = "[STATUS] == 200".into();
        values
    }

    #[test]
    fn hidden_probe_fields_never_block_a_service_check_target() {
        use super::super::check_form::CheckKindId;
        for kind in CheckKindId::ALL {
            let no_tcp = ProbeModes {
                tcp: false,
                ..modes()
            };
            let errors = with_hidden_garbage(kind).validate(Some(&no_tcp));
            for field in [
                TargetField::Protocol,
                TargetField::Port,
                TargetField::Ipv4,
                TargetField::TraceIntervalSecs,
                TargetField::PingCount,
                TargetField::MaxHops,
            ] {
                assert_eq!(
                    errors.get(field).is_some(),
                    kind.uses_probe_fields(),
                    "{kind:?} {field:?}"
                );
            }
            assert_eq!(errors.is_empty(), !kind.uses_probe_fields(), "{kind:?}");
        }
    }

    #[test]
    fn visible_fields_still_validate_for_a_service_check() {
        use super::super::check_form::CheckKindId;
        let values = TargetFormValues {
            ping_interval_secs: "abc".into(),
            host: String::new(),
            ..with_hidden_garbage(CheckKindId::Http)
        };
        let errors = values.validate(None);
        assert!(errors.get(TargetField::PingIntervalSecs).is_some());
        assert!(errors.get(TargetField::Host).is_some());
    }

    #[test]
    fn a_service_check_target_is_saved_with_defaults_for_invalid_hidden_fields() {
        use super::super::check_form::CheckKindId;
        let target = with_hidden_garbage(CheckKindId::Http).to_target();
        assert_eq!(target.protocol, ProbeProtocol::Icmp);
        assert_eq!(target.family, AddressFamily::V4Only);
        assert_eq!(target.trace_interval_secs, 300);
        assert_eq!(target.ping_count, 10);
        assert_eq!(target.max_hops, 30);

        let kept = TargetFormValues {
            ping_count: "5".into(),
            ..with_hidden_garbage(CheckKindId::Http)
        };
        assert_eq!(kept.to_target().ping_count, 5);
    }

    #[test]
    fn maps_both_families_to_any() {
        assert_eq!(to_target_family(true, true), AddressFamily::Any);
    }

    #[test]
    fn maps_ipv6_only_to_v6_only() {
        assert_eq!(to_target_family(false, true), AddressFamily::V6Only);
    }

    #[test]
    fn maps_ipv4_only_or_neither_to_v4_only() {
        assert_eq!(to_target_family(true, false), AddressFamily::V4Only);
        assert_eq!(to_target_family(false, false), AddressFamily::V4Only);
    }

    #[test]
    fn round_trips_a_tcp_target() {
        let values = TargetFormValues {
            protocol: ProtocolKind::Tcp,
            port: "8080".into(),
            id: Some("target-1".into()),
            ..valid()
        };
        let target = values.to_target();
        assert_eq!(target.protocol, ProbeProtocol::Tcp { port: 8080 });
        let restored = TargetFormValues::from_target(&target);
        assert_eq!(restored.port, "8080");
        assert_eq!(restored.protocol, ProtocolKind::Tcp);
        assert_eq!(restored.id.as_deref(), Some("target-1"));
    }

    #[test]
    fn round_trips_null_thresholds_as_empty_strings() {
        let target = TargetFormValues {
            latency_ms: String::new(),
            loss_pct: String::new(),
            ..valid()
        }
        .to_target();
        assert_eq!(target.thresholds.latency_ms, None);
        assert_eq!(target.thresholds.loss_pct, None);
        assert_eq!(TargetFormValues::from_target(&target).latency_ms, "");
    }

    #[test]
    fn a_new_target_gets_a_fresh_id() {
        let a = valid().to_target();
        let b = valid().to_target();
        assert!(a.id.starts_with("target-"));
        assert_ne!(a.id, b.id);
    }
}
