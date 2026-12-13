//! What a context menu needs to act on an app or a remote host, kept as data so menu builders
//! never reach into display strings.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use uplink_proto::actions::ProcessStart;
use uplink_proto::events::{field, EventRecord, SourceRef};
use uplink_proto::network::{AppRef, LiveView, RemoteEndpoint};

/// Separator the agent joins hosted services with in the first-seen event.
const SERVICE_SEPARATOR: &str = ", ";

/// The identity and process details of one app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppTarget {
    pub app_identity_id: String,
    pub display_name: String,
    pub exe_path: Option<String>,
    pub services: Vec<String>,
    pub systemd_unit: Option<String>,
    /// Only known for apps seen live; storage never keeps it.
    pub pid: Option<u32>,
    /// When the process behind `pid` started, in the unit the network pillar reports.
    pub process_start: Option<ProcessStart>,
    pub system_process: bool,
}

impl AppTarget {
    pub fn from_app_ref(app: &AppRef) -> Self {
        Self {
            app_identity_id: app.app_identity_id.clone(),
            display_name: app.display_name.clone(),
            exe_path: app.exe_path.clone().filter(|p| !p.is_empty()),
            services: app.services.clone(),
            systemd_unit: app.systemd_unit.clone().filter(|u| !u.is_empty()),
            pid: app.pid,
            process_start: None,
            system_process: app.system_process,
        }
    }

    /// Reads the structured fields of a first-seen event. Rows that predate them yield a target
    /// with only the identity and the given display name.
    pub fn from_event_fields(record: &EventRecord, display_name: &str) -> Self {
        let value = |key: &str| {
            record
                .fields
                .iter()
                .find(|f| f.key == key && !f.value.is_empty())
                .map(|f| f.value.as_str())
        };
        let app_identity_id = value(field::APP_ID)
            .map(str::to_owned)
            .or_else(|| match &record.source_ref {
                Some(SourceRef::NetworkApp { app_identity_id }) => Some(app_identity_id.clone()),
                _ => None,
            })
            .unwrap_or_else(|| format!("event:{}", record.id));
        Self {
            app_identity_id,
            display_name: display_name.to_owned(),
            exe_path: value(field::EXE_PATH).map(str::to_owned),
            services: value(field::SERVICES)
                .map(|s| {
                    s.split(SERVICE_SEPARATOR)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            systemd_unit: value(field::SYSTEMD_UNIT).map(str::to_owned),
            pid: value(field::PID).and_then(|pid| pid.parse().ok()),
            process_start: None,
            system_process: false,
        }
    }

    pub fn has_binary(&self) -> bool {
        self.exe_path.is_some()
    }

    pub fn service_names(&self) -> &[String] {
        &self.services
    }

    /// Hosts Windows services, or runs in a systemd `.service` unit.
    pub fn is_service(&self) -> bool {
        !self.services.is_empty()
            || self
                .systemd_unit
                .as_deref()
                .is_some_and(|unit| unit.ends_with(".service"))
    }

    /// The same target with the pid of the app's live process, or none when it is not running
    /// now.
    pub fn with_live_pid(&self, live: &LiveView) -> Self {
        let pid = live
            .apps
            .iter()
            .find(|a| a.app.app_identity_id == self.app_identity_id)
            .and_then(|a| a.app.pid);
        Self {
            pid,
            process_start: None,
            ..self.clone()
        }
    }

    /// The same target with the start time of its process, which makes it endable.
    pub fn with_process_start(&self, start: Option<ProcessStart>) -> Self {
        Self {
            process_start: start,
            ..self.clone()
        }
    }
}

/// A remote server a menu can look up or copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTarget {
    pub ip: IpAddr,
    pub port: Option<u16>,
    pub host: Option<String>,
}

impl HostTarget {
    pub fn from_remote(remote: &RemoteEndpoint) -> Self {
        Self {
            ip: remote.ip,
            port: Some(remote.port),
            host: remote.host.clone().filter(|h| !h.is_empty()),
        }
    }

    /// The host name, else the address.
    pub fn label(&self) -> String {
        self.host.clone().unwrap_or_else(|| self.ip.to_string())
    }

    /// Whether the address is routable on the internet; lookups on any other are meaningless.
    pub fn is_public(&self) -> bool {
        match self.ip {
            IpAddr::V4(ip) => is_public_v4(ip),
            IpAddr::V6(ip) => is_public_v6(ip),
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let carrier_grade_nat = a == 100 && (64..128).contains(&b);
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || carrier_grade_nat)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    let first = ip.segments()[0];
    let unique_local = first & 0xfe00 == 0xfc00;
    let link_local = first & 0xffc0 == 0xfe80;
    !(ip.is_loopback() || ip.is_multicast() || ip.is_unspecified() || unique_local || link_local)
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{Criticality, EventField, EventKind};

    use super::*;

    fn record(fields: &[(&str, &str)], source_ref: Option<SourceRef>) -> EventRecord {
        EventRecord {
            id: 4,
            ts_unix_ms: 1,
            kind: EventKind::NetworkFirstSeen,
            criticality: Criticality::Log,
            title: "New network app: Curl".into(),
            summary: String::new(),
            details: None,
            source_ref,
            dedup_key: None,
            read: true,
            fields: fields
                .iter()
                .map(|(k, v)| EventField::new(*k, *v))
                .collect(),
            path: None,
        }
    }

    #[test]
    fn reads_every_structured_field() {
        let target = AppTarget::from_event_fields(
            &record(
                &[
                    (field::APP_ID, "id-1"),
                    (field::EXE_PATH, r"C:\tools\curl.exe"),
                    (field::PID, "812"),
                    (field::SERVICES, "Dnscache, Wcmsvc"),
                    (field::SYSTEMD_UNIT, "curl.service"),
                ],
                None,
            ),
            "Curl",
        );
        assert_eq!(target.app_identity_id, "id-1");
        assert_eq!(target.display_name, "Curl");
        assert_eq!(target.exe_path.as_deref(), Some(r"C:\tools\curl.exe"));
        assert_eq!(target.pid, Some(812));
        assert_eq!(target.service_names(), ["Dnscache", "Wcmsvc"]);
        assert_eq!(target.systemd_unit.as_deref(), Some("curl.service"));
        assert!(target.has_binary() && target.is_service());
        let linux = AppTarget::from_event_fields(
            &record(&[(field::EXE_PATH, "/usr/bin/curl")], None),
            "Curl",
        );
        assert_eq!(linux.exe_path.as_deref(), Some("/usr/bin/curl"));
    }

    #[test]
    fn a_legacy_record_has_only_the_identity() {
        let source = Some(SourceRef::NetworkApp {
            app_identity_id: "curl".into(),
        });
        let target = AppTarget::from_event_fields(&record(&[], source), "Curl");
        assert_eq!(target.app_identity_id, "curl");
        assert_eq!(target.exe_path, None);
        assert_eq!(target.pid, None);
        assert!(target.services.is_empty());
        assert_eq!(target.systemd_unit, None);
        assert!(!target.has_binary() && !target.is_service());
        let orphan = AppTarget::from_event_fields(&record(&[], None), "Curl");
        assert_eq!(orphan.app_identity_id, "event:4");
    }

    #[test]
    fn a_scope_unit_is_not_a_service() {
        let mut target = AppTarget::from_event_fields(&record(&[], None), "App");
        target.systemd_unit = Some("app-1.scope".into());
        assert!(!target.is_service());
    }

    fn host(ip: &str) -> HostTarget {
        HostTarget {
            ip: ip.parse().unwrap(),
            port: None,
            host: None,
        }
    }

    #[test]
    fn only_routable_addresses_are_public() {
        for private in [
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "224.0.0.1",
            "fc00::1",
            "fe80::1",
            "::1",
            "ff02::1",
        ] {
            assert!(!host(private).is_public(), "{private}");
        }
        for public in ["1.1.1.1", "100.128.0.1", "2606:4700::1111"] {
            assert!(host(public).is_public(), "{public}");
        }
    }

    #[test]
    fn the_label_prefers_the_host_name() {
        let mut target = host("1.1.1.1");
        assert_eq!(target.label(), "1.1.1.1");
        target.host = Some("one.one.one.one".into());
        assert_eq!(target.label(), "one.one.one.one");
    }
}
