//! Services that must not be stopped, and those that need a warning.

use serde::{Deserialize, Serialize};

use super::tables;
use super::{OsFlavor, Verdict};

const LINUX_UNIT_SUFFIX: &str = ".service";
const LINUX_MAX_UNIT_BYTES: usize = 255;
const WINDOWS_MAX_SERVICE_CHARS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOp {
    Start,
    Stop,
    Restart,
}

/// Decides whether a service may be started, stopped or restarted.
pub struct ServicePolicy;

impl ServicePolicy {
    /// Starting is never refused by the deny lists (starting a stopped
    /// critical service is safe); restart follows the stop verdict.
    pub fn check(name: &str, op: ServiceOp, os: OsFlavor) -> Verdict {
        if !Self::is_valid_name(name, os) {
            return Verdict::denied(tables::INVALID_SERVICE);
        }
        if op == ServiceOp::Start {
            return Verdict::Allowed;
        }
        let (denied, warned, key, case_insensitive) = match os {
            OsFlavor::Windows => (
                tables::WIN_DENIED_SERVICES,
                tables::WIN_WARN_SERVICES,
                name,
                true,
            ),
            OsFlavor::Linux => (
                tables::LINUX_DENIED_SERVICES,
                tables::LINUX_WARN_SERVICES,
                name.strip_suffix(LINUX_UNIT_SUFFIX).unwrap_or(name),
                false,
            ),
        };
        // Exact names win over `prefix*` patterns, so `systemd-networkd` warns
        // although `systemd-*` is denied.
        for exact in [true, false] {
            let pick = |rules: &'static [tables::Rule]| {
                rules.iter().find(|rule| {
                    rule.pattern.ends_with('*') != exact && rule.matches(key, case_insensitive)
                })
            };
            if let Some(rule) = pick(denied) {
                return Verdict::denied(rule.reason);
            }
            if let Some(rule) = pick(warned) {
                return Verdict::warn(rule.reason);
            }
        }
        Verdict::Allowed
    }

    /// Windows: 1-256 characters without slashes or control characters.
    /// Linux: a systemd `.service` unit name of at most 255 bytes using
    /// `[A-Za-z0-9:_.\@-]`, with a non-empty instance for templates.
    pub fn is_valid_name(name: &str, os: OsFlavor) -> bool {
        match os {
            OsFlavor::Windows => {
                let chars = name.chars().count();
                (1..=WINDOWS_MAX_SERVICE_CHARS).contains(&chars)
                    && !name
                        .chars()
                        .any(|c| c == '/' || c == '\\' || c.is_control())
            }
            OsFlavor::Linux => {
                let Some(stem) = name.strip_suffix(LINUX_UNIT_SUFFIX) else {
                    return false;
                };
                let allowed = |c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '\\' | '@' | '-')
                };
                name.len() <= LINUX_MAX_UNIT_BYTES
                    && !stem.is_empty()
                    && !stem.starts_with('.')
                    && !stem.ends_with('@')
                    && !stem.starts_with('@')
                    && stem.matches('@').count() <= 1
                    && stem.chars().all(allowed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_windows_deny_entry_is_denied_case_insensitively() {
        for rule in tables::WIN_DENIED_SERVICES {
            for name in [
                rule.pattern.to_string(),
                rule.pattern.to_uppercase(),
                rule.pattern.to_lowercase(),
            ] {
                assert!(
                    ServicePolicy::check(&name, ServiceOp::Stop, OsFlavor::Windows).is_denied(),
                    "{name}"
                );
                assert!(
                    ServicePolicy::check(&name, ServiceOp::Restart, OsFlavor::Windows).is_denied(),
                    "{name}"
                );
                assert_eq!(
                    ServicePolicy::check(&name, ServiceOp::Start, OsFlavor::Windows),
                    Verdict::Allowed
                );
            }
        }
        assert!(
            ServicePolicy::check("Dnscache", ServiceOp::Stop, OsFlavor::Windows)
                .needs_acknowledgement()
        );
        assert_eq!(
            ServicePolicy::check("Spooler", ServiceOp::Stop, OsFlavor::Windows),
            Verdict::Allowed
        );
    }

    #[test]
    fn windows_names_are_validated() {
        assert!(ServicePolicy::check("", ServiceOp::Start, OsFlavor::Windows).is_denied());
        assert!(ServicePolicy::check("a\\b", ServiceOp::Start, OsFlavor::Windows).is_denied());
        assert!(
            ServicePolicy::check(&"x".repeat(257), ServiceOp::Stop, OsFlavor::Windows).is_denied()
        );
        assert!(ServicePolicy::is_valid_name(
            "MSSQL$SQLEXPRESS",
            OsFlavor::Windows
        ));
    }

    #[test]
    fn linux_units() {
        let check = |name: &str, op| ServicePolicy::check(name, op, OsFlavor::Linux);
        assert!(check("arcane-uplink-agent.service", ServiceOp::Stop).is_denied());
        assert!(check("systemd-journald.service", ServiceOp::Restart).is_denied());
        assert!(check("systemd-timesyncd.service", ServiceOp::Stop).is_denied());
        assert!(check("user@1000.service", ServiceOp::Stop).is_denied());
        assert!(check("getty@tty1.service", ServiceOp::Stop).is_denied());
        assert!(check("gdm.service", ServiceOp::Stop)
            .reason()
            .unwrap()
            .contains("desktop session"));
        assert!(check("dbus.service", ServiceOp::Stop).is_denied());
        assert_eq!(check("dbus.service", ServiceOp::Start), Verdict::Allowed);
        assert!(check("NetworkManager.service", ServiceOp::Stop).needs_acknowledgement());
        assert!(check("ssh.service", ServiceOp::Restart).needs_acknowledgement());
        assert_eq!(check("nginx.service", ServiceOp::Stop), Verdict::Allowed);
        assert!(check("systemd-networkd.service", ServiceOp::Stop).needs_acknowledgement());
        assert!(check("systemd-resolved.service", ServiceOp::Stop).needs_acknowledgement());
    }

    #[test]
    fn linux_names_are_validated() {
        for name in [
            "foo.socket",
            "../x.service",
            "x/y.service",
            ".service",
            "foo",
            "a b.service",
            "tmpl@.service",
            "@x.service",
        ] {
            assert!(
                ServicePolicy::check(name, ServiceOp::Start, OsFlavor::Linux).is_denied(),
                "{name}"
            );
        }
        assert!(ServicePolicy::is_valid_name(
            "container@web\\x2d1.service",
            OsFlavor::Linux
        ));
        let long = format!("{}.service", "a".repeat(250));
        assert!(!ServicePolicy::is_valid_name(&long, OsFlavor::Linux));
    }
}
