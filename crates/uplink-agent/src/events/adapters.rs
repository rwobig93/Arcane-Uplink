//! Maps what the pillars already publish to alerts into [`EventDraft`]s, so
//! the event log is fed without touching the collectors.

use uplink_proto::alerts::AlertInput;
use uplink_proto::events::{field, EventKind, SourceRef};
use uplink_proto::host_changes::{DeviceInfo, FileChangeKind, HostChange};
use uplink_proto::installs::{InstallEvent, InstallEventKind, InstallScope, PackageRecord};
use uplink_proto::network::{ActivityEvent, AppRef, Direction, ThresholdSource};
use uplink_proto::reachability::ReachabilityEvent;

use super::EventDraft;

/// The draft for one pillar input, `None` for inputs that are not events.
/// `Metric` is matched first and allocates nothing: it is the hot path.
pub fn from_alert_input(input: &AlertInput) -> Option<EventDraft> {
    match input {
        AlertInput::Metric { .. } | AlertInput::CollectorHealth { .. } => None,
        AlertInput::Install(event) => from_install(event),
        AlertInput::Network(event) => from_network(event),
        AlertInput::Reachability(event) => from_reachability(event),
        AlertInput::HostChange(change) => from_host_change(change),
    }
}

pub(super) fn target_down_title(target: &str) -> String {
    format!("Target down: {target}")
}

pub(super) fn target_down_summary(target: &str) -> String {
    format!("{target} stopped responding")
}

fn from_install(event: &InstallEvent) -> Option<EventDraft> {
    let package = &event.package;
    if package.hidden {
        return None;
    }
    let version = package.version.as_deref();
    let (kind, title, summary) = match &event.kind {
        InstallEventKind::Installed => (
            EventKind::InstallAdded,
            format!("Installed: {}", package.name),
            describe(&package.name, version, "was installed"),
        ),
        InstallEventKind::Updated { from_version } => (
            EventKind::InstallUpdated,
            format!("Updated: {}", package.name),
            match (from_version.as_deref(), version) {
                (Some(from), Some(to)) => format!("{} updated from {from} to {to}", package.name),
                _ => describe(&package.name, version, "was updated"),
            },
        ),
        InstallEventKind::Uninstalled => (
            EventKind::InstallRemoved,
            format!("Removed: {}", package.name),
            describe(&package.name, version, "was removed"),
        ),
        InstallEventKind::Failed { reason } => (
            EventKind::InstallFailed,
            format!("Install failed: {}", package.name),
            format!("{} failed to install: {reason}", package.name),
        ),
    };
    let dedup = format!(
        "install:{}:{}:{}",
        kind.id(),
        package.key.0,
        version.unwrap_or("-")
    );
    let mut draft = EventDraft::new(kind, event.ts_unix_ms, title, summary)
        .with_source_ref(SourceRef::InstallPackage {
            key: package.key.0.clone(),
        })
        .with_dedup_key(dedup)
        .with_field(field::PACKAGE_NAME, package.name.clone())
        .with_field(field::PACKAGE_SOURCE, package.source.label())
        .with_field(field::DETECTED_BY, event.detected_by.label())
        .with_field(field::SCOPE, scope_label(&package.scope));
    if let Some(version) = version {
        draft = draft.with_field(field::PACKAGE_VERSION, version);
    }
    if let Some(publisher) = &package.publisher {
        draft = draft.with_field(field::PUBLISHER, publisher.clone());
    }
    if let Some(location) = &package.install_location {
        draft = draft.with_field(field::INSTALL_LOCATION, location.clone());
    }
    if let Some(size) = package.size_bytes {
        draft = draft.with_field(field::SIZE_BYTES, size.to_string());
    }
    if let Some(id) = &package.app_identity_id {
        draft = draft.with_field(field::APP_ID, id.clone());
    }
    for (extra, key) in [
        ("uninstall_string", field::UNINSTALL_STRING),
        ("arch", field::ARCH),
        ("repository", field::REPOSITORY),
    ] {
        if let Some(value) = package.extra.get(extra) {
            draft = draft.with_field(key, value.clone());
        }
    }
    match &event.kind {
        InstallEventKind::Updated {
            from_version: Some(from),
        } => draft = draft.with_field(field::FROM_VERSION, from.clone()),
        InstallEventKind::Failed { reason } => {
            draft = draft.with_field(field::FAILURE_REASON, reason.clone());
        }
        _ => {}
    }
    if let Some(path) = install_path(package) {
        draft = draft.with_path(path);
    }
    Some(draft)
}

fn scope_label(scope: &InstallScope) -> String {
    match scope {
        InstallScope::System => "system".into(),
        InstallScope::User { user } => format!("user:{user}"),
    }
}

/// The install location when it is an absolute local path, otherwise the
/// directory of the uninstaller executable. Existence is not checked.
fn install_path(package: &PackageRecord) -> Option<String> {
    package
        .install_location
        .as_deref()
        .map(|location| location.trim().trim_matches('"'))
        .filter(|location| is_local_absolute(location))
        .map(str::to_owned)
        .or_else(|| {
            package
                .extra
                .get("uninstall_string")
                .and_then(|command| uninstaller_dir(command))
        })
}

/// A drive-letter path or a rooted Unix path; UNC and URL forms are not local.
fn is_local_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    drive || (path.starts_with('/') && !path.starts_with("//"))
}

/// Directory of the executable named by an uninstall command line: the
/// quoted part when quoted, else up to the first `.exe`, else the first
/// token.
fn uninstaller_dir(command: &str) -> Option<String> {
    let command = command.trim();
    let exe = if let Some(rest) = command.strip_prefix('"') {
        rest.split('"').next()?
    } else if let Some(end) = command.to_ascii_lowercase().find(".exe") {
        &command[..end + ".exe".len()]
    } else {
        command.split_whitespace().next()?
    };
    if !is_local_absolute(exe) {
        return None;
    }
    let split = exe.rfind(['\\', '/'])?;
    let dir = &exe[..split];
    // `C:\setup.exe` has the root `C:` as its directory.
    let dir = if dir.ends_with(':') {
        &exe[..=split]
    } else {
        dir
    };
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn describe(name: &str, version: Option<&str>, what: &str) -> String {
    match version {
        Some(version) => format!("{name} {version} {what}"),
        None => format!("{name} {what}"),
    }
}

/// Bytes per second as megabits per second, one decimal.
fn mbps(bytes_per_sec: f64) -> String {
    format!("{:.1}", bytes_per_sec * 8.0 / 1_000_000.0)
}

fn throughput_draft(
    app: &AppRef,
    direction: Direction,
    observed_bps: f64,
    threshold_bps: u64,
    ts_unix_ms: i64,
) -> EventDraft {
    let observed = mbps(observed_bps);
    let threshold = mbps(threshold_bps as f64);
    let label = match direction {
        Direction::Outbound => "Outbound",
        Direction::Inbound => "Inbound",
        Direction::Unknown => "Combined",
    };
    let mut draft = EventDraft::new(
        EventKind::NetworkThroughput,
        ts_unix_ms,
        "High network throughput",
        format!(
            "{} at {observed} Mbps (threshold {threshold} Mbps)",
            app.display_name
        ),
    )
    .with_source_ref(SourceRef::NetworkApp {
        app_identity_id: app.app_identity_id.clone(),
    })
    .with_dedup_key(format!("thr:{}:{label}", app.app_identity_id))
    .with_field(field::APP_ID, app.app_identity_id.clone())
    .with_field(field::APP_NAME, app.display_name.clone())
    .with_field(field::OBSERVED_MBPS, observed)
    .with_field(field::THRESHOLD_MBPS, threshold)
    .with_field(field::DIRECTION, label);
    if let Some(path) = &app.exe_path {
        draft = draft
            .with_field(field::EXE_PATH, path.clone())
            .with_path(path.clone());
    }
    if let Some(pid) = app.pid {
        draft = draft.with_field(field::PID, pid.to_string());
    }
    draft
}

fn from_network(event: &ActivityEvent) -> Option<EventDraft> {
    if let ActivityEvent::BandwidthThresholdCrossed {
        app,
        direction,
        observed_bps,
        threshold_bps,
        above: true,
        ts_unix_ms,
        source: ThresholdSource::EventWatch,
    } = event
    {
        return Some(throughput_draft(
            app,
            *direction,
            *observed_bps,
            *threshold_bps,
            *ts_unix_ms,
        ));
    }
    let ActivityEvent::NewAppConnection {
        app,
        remote,
        transport,
        ts_unix_ms,
    } = event
    else {
        return None;
    };
    let target = match &remote.host {
        Some(host) => format!("{host}:{}", remote.port),
        None => format!("{}:{}", remote.ip, remote.port),
    };
    let (kind, noun) = if app.is_service() {
        (EventKind::NetworkServiceFirstSeen, "service")
    } else {
        (EventKind::NetworkFirstSeen, "app")
    };
    let mut draft = EventDraft::new(
        kind,
        *ts_unix_ms,
        format!("New network {noun}: {}", app.display_name),
        format!(
            "{} ({noun}) made its first {} connection, to {target}",
            app.display_name,
            transport.label()
        ),
    )
    .with_source_ref(SourceRef::NetworkApp {
        app_identity_id: app.app_identity_id.clone(),
    })
    .with_dedup_key(format!("net:{}", app.app_identity_id))
    .with_system_process(app.system_process);
    draft = draft
        .with_field(field::APP_ID, app.app_identity_id.clone())
        .with_field(field::APP_NAME, app.display_name.clone())
        .with_field(field::TRANSPORT, transport.label())
        .with_field(field::REMOTE_IP, remote.ip.to_string())
        .with_field(field::REMOTE_PORT, remote.port.to_string())
        .with_field(field::SERVICES, app.services.join(", "));
    if let Some(path) = &app.exe_path {
        draft = draft
            .with_field(field::EXE_PATH, path.clone())
            .with_path(path.clone());
    }
    if let Some(pid) = app.pid {
        draft = draft.with_field(field::PID, pid.to_string());
    }
    if let Some(unit) = &app.systemd_unit {
        draft = draft.with_field(field::SYSTEMD_UNIT, unit.clone());
    }
    if let Some(host) = &remote.host {
        draft = draft
            .with_field(field::REMOTE_HOST, host.clone())
            .with_field(field::HOST_SOURCE, format!("{:?}", remote.host_source));
    }
    if let Some(country) = remote
        .geo
        .as_ref()
        .and_then(|geo| geo.country_code.as_deref())
    {
        draft = draft.with_field(field::COUNTRY, country);
    }
    if let Some(asn) = &remote.asn {
        let value = match &asn.org {
            Some(org) => format!("AS{} {org}", asn.number),
            None => format!("AS{}", asn.number),
        };
        draft = draft.with_field(field::ASN, value);
    }
    Some(draft)
}

/// Only an endpoint going down opens an incident; recoveries and the
/// per-measurement signals stay in the reachability history.
fn from_reachability(event: &ReachabilityEvent) -> Option<EventDraft> {
    let ReachabilityEvent::EndpointDown {
        target_id,
        consecutive_failures,
        blamed_hop,
        ts_unix_ms,
    } = event
    else {
        return None;
    };
    let blamed = blamed_hop.as_ref().map(|hop| match hop.address {
        Some(address) => format!("hop {} ({address})", hop.ttl),
        None => format!("hop {}", hop.ttl),
    });
    Some(
        EventDraft::new(
            EventKind::ReachabilityIncident,
            *ts_unix_ms,
            target_down_title(target_id),
            target_down_summary(target_id),
        )
        .with_field(field::TARGET, target_id.clone())
        .with_field(
            field::CONSECUTIVE_FAILURES,
            consecutive_failures.to_string(),
        )
        .with_field(field::BLAMED_HOP, blamed.unwrap_or_default())
        .with_source_ref(SourceRef::ReachabilityTarget {
            target_id: target_id.clone(),
        })
        .with_dedup_key(format!("reach:{target_id}")),
    )
}

fn from_host_change(change: &HostChange) -> Option<EventDraft> {
    match change {
        HostChange::DeviceAdded { device, ts_unix_ms } => Some(device_draft(
            EventKind::DeviceAdded,
            device,
            *ts_unix_ms,
            "Device connected",
            "was connected",
        )),
        HostChange::DeviceRemoved { device, ts_unix_ms } => Some(device_draft(
            EventKind::DeviceRemoved,
            device,
            *ts_unix_ms,
            "Device disconnected",
            "was disconnected",
        )),
        HostChange::HardwareChanged {
            class,
            before,
            after,
            ts_unix_ms,
        } => {
            let hardware = class.hardware()?;
            let (device, verb, title, what) = match (before, after) {
                (None, Some(after)) => (after, "added", "Hardware added", "was added"),
                (Some(before), None) => (before, "removed", "Hardware removed", "was removed"),
                (Some(_), Some(after)) => (after, "changed", "Hardware changed", "changed"),
                (None, None) => return None,
            };
            let mut draft = device_draft(
                EventKind::HardwareChanged(hardware),
                device,
                *ts_unix_ms,
                title,
                what,
            )
            .with_dedup_key(format!(
                "hardware:{}:{}:{verb}:{}",
                class.id(),
                device.id,
                device.name
            ));
            if let (Some(before), Some(after)) = (before, after) {
                draft = draft
                    .with_field(field::WAS, before.name.clone())
                    .with_field(field::NOW, after.name.clone());
            }
            Some(draft)
        }
        HostChange::FileChanged {
            path,
            change,
            ts_unix_ms,
        } => {
            let verb = match change {
                FileChangeKind::Created => "created",
                FileChangeKind::Modified => "modified",
                FileChangeKind::Removed => "removed",
                FileChangeKind::Renamed => "renamed",
            };
            let mut draft = EventDraft::new(
                EventKind::SystemFileChanged,
                *ts_unix_ms,
                format!("System file {verb}"),
                format!("{path} was {verb}"),
            )
            .with_dedup_key(format!("file:{path}:{verb}"))
            .with_field(field::FILE_PATH, path.clone())
            .with_field(field::CHANGE, verb);
            if is_local_absolute(path) {
                draft = draft.with_path(path.clone());
            }
            Some(draft)
        }
    }
}

fn device_draft(
    kind: EventKind,
    device: &DeviceInfo,
    ts_unix_ms: i64,
    title: &str,
    what: &str,
) -> EventDraft {
    let mut draft = EventDraft::new(
        kind.clone(),
        ts_unix_ms,
        format!("{title}: {}", device.name),
        format!("{} {what}", device.name),
    )
    .with_source_ref(SourceRef::Device {
        device_id: device.id.clone(),
    })
    .with_dedup_key(format!("device:{}:{}", kind.id(), device.id))
    .with_field(field::DEVICE_CLASS, device.class.id())
    .with_field(field::DEVICE_ID, device.id.clone())
    .with_field(field::DEVICE_NAME, device.name.clone());
    if let Some(details) = &device.details {
        draft = draft.with_details(details.clone());
    }
    draft
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use uplink_core::collector::CollectorHealth;
    use uplink_proto::events::HardwareClass;
    use uplink_proto::host_changes::DeviceClass;
    use uplink_proto::installs::{PackageKey, PackageSourceKind};
    use uplink_proto::network::{AppRef, Direction, HostSource, RemoteEndpoint, Transport};

    use super::*;

    fn app() -> AppRef {
        AppRef {
            app_identity_id: "app-1".into(),
            display_name: "Curl".into(),
            exe_path: Some("/usr/bin/curl".into()),
            pid: Some(7),
            services: Vec::new(),
            systemd_unit: None,
            system_process: false,
        }
    }

    fn remote() -> RemoteEndpoint {
        RemoteEndpoint {
            ip: IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)),
            port: 443,
            host: Some("example.test".into()),
            host_source: HostSource::DnsObserved,
            geo: None,
            asn: None,
        }
    }

    fn field_value<'a>(draft: &'a EventDraft, key: &str) -> Option<&'a str> {
        draft
            .fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
    }

    fn install_draft(package: PackageRecord, kind: InstallEventKind) -> EventDraft {
        from_install(&InstallEvent {
            package,
            kind,
            ts_unix_ms: 1,
            precision: uplink_proto::installs::TimestampPrecision::Exact,
            detected_by: PackageSourceKind::WindowsRegistry,
        })
        .expect("draft")
    }

    #[test]
    fn install_events_carry_every_package_detail() {
        let mut package = PackageRecord::new(
            PackageKey("msi:abc".into()),
            "Editor",
            PackageSourceKind::Msi,
        );
        package.version = Some("2.0".into());
        package.publisher = Some("Contoso".into());
        package.install_location = Some(r"C:\Program Files\Editor".into());
        package.size_bytes = Some(1024);
        package.app_identity_id = Some("app-9".into());
        package.scope = InstallScope::User {
            user: "rick".into(),
        };
        package
            .extra
            .insert("uninstall_string".into(), r"C:\Editor\unins.exe /S".into());
        package.extra.insert("arch".into(), "x64".into());
        package.extra.insert("repository".into(), "main".into());

        let draft = install_draft(
            package,
            InstallEventKind::Updated {
                from_version: Some("1.0".into()),
            },
        );
        for (key, expected) in [
            (field::PACKAGE_VERSION, "2.0"),
            (field::FROM_VERSION, "1.0"),
            (field::PUBLISHER, "Contoso"),
            (field::INSTALL_LOCATION, r"C:\Program Files\Editor"),
            (field::PACKAGE_SOURCE, "msi"),
            (field::DETECTED_BY, "registry"),
            (field::SCOPE, "user:rick"),
            (field::SIZE_BYTES, "1024"),
            (field::APP_ID, "app-9"),
            (field::UNINSTALL_STRING, r"C:\Editor\unins.exe /S"),
            (field::ARCH, "x64"),
            (field::REPOSITORY, "main"),
        ] {
            assert_eq!(field_value(&draft, key), Some(expected), "{key}");
        }
        assert_eq!(draft.path.as_deref(), Some(r"C:\Program Files\Editor"));
        assert_eq!(draft.details, None);
    }

    #[test]
    fn a_failed_install_records_the_reason() {
        let package = PackageRecord::new(
            PackageKey("msi:abc".into()),
            "Editor",
            PackageSourceKind::Msi,
        );
        let draft = install_draft(
            package,
            InstallEventKind::Failed {
                reason: "1603".into(),
            },
        );
        assert_eq!(field_value(&draft, field::FAILURE_REASON), Some("1603"));
        assert_eq!(draft.path, None);
    }

    #[test]
    fn a_missing_install_location_falls_back_to_the_uninstaller_directory() {
        let cases = [
            (
                r#""C:\Program Files\Editor\unins000.exe" /SILENT"#,
                Some(r"C:\Program Files\Editor"),
            ),
            (
                r"C:\Program Files\Editor\unins000.exe /S",
                Some(r"C:\Program Files\Editor"),
            ),
            ("C:\\setup.exe", Some("C:\\")),
            (r"MsiExec.exe /X{ABC}", None),
            (r"\\server\share\unins.exe", None),
        ];
        for (command, expected) in cases {
            let mut package = PackageRecord::new(
                PackageKey("np:x".into()),
                "Editor",
                PackageSourceKind::WindowsRegistry,
            );
            package
                .extra
                .insert("uninstall_string".into(), command.into());
            let draft = install_draft(package.clone(), InstallEventKind::Installed);
            assert_eq!(draft.path.as_deref(), expected, "{command}");

            package.install_location = Some("https://example.test".into());
            let draft = install_draft(package, InstallEventKind::Installed);
            assert_eq!(draft.path.as_deref(), expected, "non-local {command}");
        }
    }

    #[test]
    fn network_events_carry_process_and_endpoint_details() {
        let mut app = app();
        app.services = vec!["Dnscache".into(), "Wcmsvc".into()];
        app.systemd_unit = Some("curl.service".into());
        let mut remote = remote();
        remote.geo = Some(uplink_proto::network::EndpointGeo {
            country_code: Some("SE".into()),
            ..Default::default()
        });
        remote.asn = Some(uplink_proto::network::EndpointAsn {
            number: 64500,
            org: Some("Example".into()),
        });
        let draft = from_network(&ActivityEvent::NewAppConnection {
            app,
            remote,
            transport: Transport::Udp,
            ts_unix_ms: 1,
        })
        .expect("draft");
        for (key, expected) in [
            (field::EXE_PATH, "/usr/bin/curl"),
            (field::PID, "7"),
            (field::SERVICES, "Dnscache, Wcmsvc"),
            (field::SYSTEMD_UNIT, "curl.service"),
            (field::REMOTE_IP, "203.0.113.9"),
            (field::REMOTE_PORT, "443"),
            (field::REMOTE_HOST, "example.test"),
            (field::HOST_SOURCE, "DnsObserved"),
            (field::COUNTRY, "SE"),
            (field::ASN, "AS64500 Example"),
            (field::TRANSPORT, "udp"),
            (field::APP_ID, "app-1"),
        ] {
            assert_eq!(field_value(&draft, key), Some(expected), "{key}");
        }
        assert_eq!(draft.path.as_deref(), Some("/usr/bin/curl"));
        assert_eq!(draft.details, None);
    }

    #[test]
    fn network_apps_without_an_executable_have_no_path() {
        let mut app = app();
        app.exe_path = None;
        let draft = from_network(&ActivityEvent::NewAppConnection {
            app,
            remote: remote(),
            transport: Transport::Tcp,
            ts_unix_ms: 1,
        })
        .expect("draft");
        assert_eq!(draft.path, None);
        assert_eq!(field_value(&draft, field::EXE_PATH), None);
    }

    #[test]
    fn reachability_incidents_carry_target_failures_and_blamed_hop() {
        let hop = uplink_proto::reachability::HopRef {
            ttl: 4,
            address: Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
            enrichment: None,
        };
        let draft = from_reachability(&ReachabilityEvent::EndpointDown {
            target_id: "gw".into(),
            consecutive_failures: 3,
            blamed_hop: Some(hop),
            ts_unix_ms: 9,
        })
        .expect("draft");
        assert_eq!(field_value(&draft, field::TARGET), Some("gw"));
        assert_eq!(field_value(&draft, field::CONSECUTIVE_FAILURES), Some("3"));
        assert_eq!(
            field_value(&draft, field::BLAMED_HOP),
            Some("hop 4 (10.0.0.1)")
        );
        assert_eq!(draft.path, None);
    }

    #[test]
    fn system_file_events_record_the_path_and_change() {
        let draft = from_alert_input(&AlertInput::HostChange(HostChange::FileChanged {
            path: "/etc/hosts".into(),
            change: FileChangeKind::Removed,
            ts_unix_ms: 8,
        }))
        .expect("draft");
        assert_eq!(field_value(&draft, field::FILE_PATH), Some("/etc/hosts"));
        assert_eq!(field_value(&draft, field::CHANGE), Some("removed"));
        assert_eq!(draft.path.as_deref(), Some("/etc/hosts"));
    }

    #[test]
    fn metrics_and_collector_health_produce_no_draft() {
        let metric = AlertInput::Metric {
            series: "resources.cpu.total_pct".into(),
            value: 99.0,
            ts_unix_ms: 1,
        };
        let health = AlertInput::CollectorHealth {
            collector: "x".into(),
            health: CollectorHealth::Healthy,
            ts_unix_ms: 1,
        };
        assert_eq!(from_alert_input(&metric), None);
        assert_eq!(from_alert_input(&health), None);
    }

    #[test]
    fn a_new_app_connection_is_a_network_first_seen_event() {
        let draft = from_alert_input(&AlertInput::Network(ActivityEvent::NewAppConnection {
            app: app(),
            remote: remote(),
            transport: Transport::Tcp,
            ts_unix_ms: 42,
        }))
        .expect("draft");
        assert_eq!(draft.kind, EventKind::NetworkFirstSeen);
        assert_eq!(draft.ts_unix_ms, 42);
        assert_eq!(draft.title, "New network app: Curl");
        assert!(draft.summary.contains("Curl (app)"));
        assert!(draft.summary.contains("example.test:443"));
        assert_eq!(draft.dedup_key.as_deref(), Some("net:app-1"));
        assert_eq!(
            draft.source_ref,
            Some(SourceRef::NetworkApp {
                app_identity_id: "app-1".into()
            })
        );
    }

    fn new_connection_draft(app: AppRef) -> EventDraft {
        from_alert_input(&AlertInput::Network(ActivityEvent::NewAppConnection {
            app,
            remote: remote(),
            transport: Transport::Tcp,
            ts_unix_ms: 42,
        }))
        .expect("draft")
    }

    #[test]
    fn a_service_app_is_a_network_service_first_seen_event() {
        let windows = AppRef {
            services: vec!["Dnscache".into()],
            ..app()
        };
        let linux = AppRef {
            systemd_unit: Some("sshd.service".into()),
            ..app()
        };
        for service in [windows, linux] {
            let draft = new_connection_draft(service);
            assert_eq!(draft.kind, EventKind::NetworkServiceFirstSeen);
            assert_eq!(draft.title, "New network service: Curl");
            assert!(draft.summary.contains("Curl (service)"));
            assert_eq!(draft.dedup_key.as_deref(), Some("net:app-1"));
        }
    }

    fn subject_of(draft: &EventDraft) -> uplink_proto::events::ExclusionKey {
        uplink_proto::events::ExclusionKey::of(
            &draft.kind,
            draft.source_ref.as_ref(),
            &draft.fields,
            draft.path.as_deref(),
        )
        .expect("an entity")
    }

    #[test]
    fn a_hosted_service_is_excluded_by_program_and_service_name() {
        use uplink_proto::events::{EventSettings, ExclusionMatcher};
        let svchost = r"C:\Windows\System32\svchost.exe";
        let hosting = |service: &str| {
            new_connection_draft(AppRef {
                app_identity_id: format!("svc-{service}"),
                exe_path: Some(svchost.into()),
                services: vec![service.into()],
                ..app()
            })
        };
        let dnscache = subject_of(&hosting("Dnscache"));
        assert_eq!(dnscache.subject, Some(format!("{svchost}|Dnscache")));
        let kind = EventKind::NetworkServiceFirstSeen;
        let settings = EventSettings::default()
            .with_exclusion(&kind, dnscache.clone().into_pattern_exclusion());
        let (matcher, _) = ExclusionMatcher::compile(&settings);
        assert!(matcher.excludes(&kind, &dnscache));
        assert!(!matcher.excludes(&kind, &subject_of(&hosting("Wcmsvc"))));

        let unit = subject_of(&new_connection_draft(AppRef {
            systemd_unit: Some("sshd.service".into()),
            services: vec!["ignored".into()],
            ..app()
        }));
        assert_eq!(unit.subject.as_deref(), Some("/usr/bin/curl|sshd.service"));
    }

    #[test]
    fn a_system_file_draft_is_excluded_by_its_path() {
        let draft = from_alert_input(&AlertInput::HostChange(HostChange::FileChanged {
            path: "/etc/hosts".into(),
            change: FileChangeKind::Created,
            ts_unix_ms: 1,
        }))
        .expect("draft");
        let key = subject_of(&draft);
        assert_eq!(key.subject.as_deref(), Some("/etc/hosts"));
        assert_eq!(key.pattern.as_deref(), Some("^/etc/hosts$"));
    }

    #[test]
    fn a_scope_unit_or_plain_app_stays_a_network_app_event() {
        let scope = AppRef {
            systemd_unit: Some("app-firefox.scope".into()),
            ..app()
        };
        let kernel_thread = AppRef {
            exe_path: None,
            pid: Some(2),
            ..app()
        };
        for plain in [app(), scope, kernel_thread] {
            let draft = new_connection_draft(plain);
            assert_eq!(draft.kind, EventKind::NetworkFirstSeen);
            assert_eq!(draft.title, "New network app: Curl");
        }
    }

    #[test]
    fn the_draft_carries_the_system_process_flag() {
        assert!(!new_connection_draft(app()).system_process);
        let system = new_connection_draft(AppRef {
            system_process: true,
            ..app()
        });
        assert!(system.system_process);
        let service = new_connection_draft(AppRef {
            services: vec!["Dnscache".into()],
            system_process: true,
            ..app()
        });
        assert_eq!(service.kind, EventKind::NetworkServiceFirstSeen);
        assert!(service.system_process);
    }

    fn crossing(source: ThresholdSource, above: bool) -> AlertInput {
        AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
            app: app(),
            direction: Direction::Unknown,
            observed_bps: 70_000_000.0,
            threshold_bps: 62_500_000,
            above,
            ts_unix_ms: 1,
            source,
        })
    }

    #[test]
    fn throughput_dedup_keys_differ_per_direction() {
        let key = |direction| {
            let input = AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
                app: app(),
                direction,
                observed_bps: 70_000_000.0,
                threshold_bps: 62_500_000,
                above: true,
                ts_unix_ms: 1,
                source: ThresholdSource::EventWatch,
            });
            from_alert_input(&input).expect("draft").dedup_key
        };
        let keys = [
            key(Direction::Unknown),
            key(Direction::Inbound),
            key(Direction::Outbound),
        ];
        assert_eq!(keys[1].as_deref(), Some("thr:app-1:Inbound"));
        assert_eq!(keys[2].as_deref(), Some("thr:app-1:Outbound"));
        assert_ne!(keys[0], keys[1]);
        assert_ne!(keys[1], keys[2]);
        assert_ne!(keys[0], keys[2]);
    }

    #[test]
    fn rule_bandwidth_crossings_are_not_events() {
        assert_eq!(
            from_alert_input(&crossing(ThresholdSource::Rule, true)),
            None
        );
    }

    #[test]
    fn watch_crossings_above_the_threshold_are_throughput_events() {
        let draft = from_alert_input(&crossing(ThresholdSource::EventWatch, true)).expect("draft");
        assert_eq!(draft.kind, EventKind::NetworkThroughput);
        assert_eq!(draft.title, "High network throughput");
        assert_eq!(draft.summary, "Curl at 560.0 Mbps (threshold 500.0 Mbps)");
        assert_eq!(draft.dedup_key.as_deref(), Some("thr:app-1:Combined"));
        assert_eq!(
            draft.source_ref,
            Some(SourceRef::NetworkApp {
                app_identity_id: "app-1".into()
            })
        );
        let value = |key: &str| {
            draft
                .fields
                .iter()
                .find(|f| f.key == key)
                .map(|f| f.value.as_str())
        };
        assert_eq!(value(field::OBSERVED_MBPS), Some("560.0"));
        assert_eq!(value(field::THRESHOLD_MBPS), Some("500.0"));
        assert_eq!(value(field::DIRECTION), Some("Combined"));
        assert_eq!(value(field::EXE_PATH), Some("/usr/bin/curl"));
        assert_eq!(value(field::PID), Some("7"));
        assert_eq!(value(field::APP_NAME), Some("Curl"));
        assert_eq!(value(field::APP_ID), Some("app-1"));
    }

    #[test]
    fn watch_crossings_back_below_the_threshold_are_not_events() {
        assert_eq!(
            from_alert_input(&crossing(ThresholdSource::EventWatch, false)),
            None
        );
    }

    #[test]
    fn only_an_endpoint_going_down_opens_a_reachability_incident() {
        let down = AlertInput::Reachability(ReachabilityEvent::EndpointDown {
            target_id: "gw".into(),
            consecutive_failures: 3,
            blamed_hop: None,
            ts_unix_ms: 9,
        });
        let draft = from_alert_input(&down).expect("draft");
        assert_eq!(draft.kind, EventKind::ReachabilityIncident);
        assert_eq!(draft.dedup_key.as_deref(), Some("reach:gw"));
        assert_eq!(draft.title, "Target down: gw");
        assert_eq!(draft.summary, "gw stopped responding");
        let recovered = AlertInput::Reachability(ReachabilityEvent::EndpointRecovered {
            target_id: "gw".into(),
            down_for_ms: 5,
            ts_unix_ms: 10,
        });
        assert_eq!(from_alert_input(&recovered), None);
    }

    fn install(kind: InstallEventKind, hidden: bool) -> AlertInput {
        use uplink_proto::installs::{
            PackageKey, PackageRecord, PackageSourceKind, TimestampPrecision,
        };
        let mut package = PackageRecord::new(
            PackageKey("msi:abc".into()),
            "Editor",
            PackageSourceKind::Msi,
        );
        package.version = Some("2.0".into());
        package.hidden = hidden;
        AlertInput::Install(Box::new(InstallEvent {
            package,
            kind,
            ts_unix_ms: 77,
            precision: TimestampPrecision::Exact,
            detected_by: PackageSourceKind::Msi,
        }))
    }

    fn device(class: DeviceClass, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: format!("{}:1", class.id()),
            class,
            name: name.into(),
            details: Some("details".into()),
        }
    }

    #[test]
    fn device_changes_map_to_device_events() {
        let mouse = device(DeviceClass::Usb, "Mouse");
        let added = from_alert_input(&AlertInput::HostChange(HostChange::DeviceAdded {
            device: mouse.clone(),
            ts_unix_ms: 11,
        }))
        .expect("draft");
        assert_eq!(added.kind, EventKind::DeviceAdded);
        assert_eq!(added.ts_unix_ms, 11);
        assert_eq!(added.title, "Device connected: Mouse");
        assert_eq!(added.details.as_deref(), Some("details"));
        assert_eq!(
            added.source_ref,
            Some(SourceRef::Device {
                device_id: "usb:1".into()
            })
        );
        assert_eq!(
            added.dedup_key.as_deref(),
            Some("device:device_added:usb:1")
        );

        let removed = from_alert_input(&AlertInput::HostChange(HostChange::DeviceRemoved {
            device: mouse,
            ts_unix_ms: 12,
        }))
        .expect("draft");
        assert_eq!(removed.kind, EventKind::DeviceRemoved);
        assert_eq!(removed.title, "Device disconnected: Mouse");
        assert_eq!(removed.summary, "Mouse was disconnected");
        assert_eq!(
            removed.dedup_key.as_deref(),
            Some("device:device_removed:usb:1")
        );
    }

    #[test]
    fn hardware_changes_map_to_their_class() {
        let before = device(DeviceClass::Monitor, "Dell 24");
        let after = device(DeviceClass::Monitor, "Dell 27");
        let changed = from_alert_input(&AlertInput::HostChange(HostChange::HardwareChanged {
            class: DeviceClass::Monitor,
            before: Some(before.clone()),
            after: Some(after.clone()),
            ts_unix_ms: 3,
        }))
        .expect("draft");
        assert_eq!(
            changed.kind,
            EventKind::HardwareChanged(HardwareClass::Monitor)
        );
        assert_eq!(changed.title, "Hardware changed: Dell 27");
        assert_eq!(field_value(&changed, "was"), Some("Dell 24"));
        assert_eq!(field_value(&changed, "now"), Some("Dell 27"));
        assert_eq!(field_value(&changed, field::DEVICE_CLASS), Some("monitor"));
        assert_eq!(field_value(&changed, field::DEVICE_ID), Some("monitor:1"));

        let added = from_alert_input(&AlertInput::HostChange(HostChange::HardwareChanged {
            class: DeviceClass::Monitor,
            before: None,
            after: Some(after),
            ts_unix_ms: 4,
        }))
        .expect("draft");
        assert_eq!(added.title, "Hardware added: Dell 27");
        assert_ne!(added.dedup_key, changed.dedup_key);

        let not_hardware = AlertInput::HostChange(HostChange::HardwareChanged {
            class: DeviceClass::Usb,
            before: None,
            after: Some(device(DeviceClass::Usb, "Mouse")),
            ts_unix_ms: 5,
        });
        assert_eq!(from_alert_input(&not_hardware), None);
    }

    #[test]
    fn file_changes_map_to_system_file_events() {
        let draft = from_alert_input(&AlertInput::HostChange(HostChange::FileChanged {
            path: "/etc/hosts".into(),
            change: FileChangeKind::Modified,
            ts_unix_ms: 8,
        }))
        .expect("draft");
        assert_eq!(draft.kind, EventKind::SystemFileChanged);
        assert_eq!(draft.summary, "/etc/hosts was modified");
        assert_eq!(draft.dedup_key.as_deref(), Some("file:/etc/hosts:modified"));
    }

    #[test]
    fn install_changes_map_to_their_event_kinds() {
        let cases = [
            (InstallEventKind::Installed, EventKind::InstallAdded),
            (
                InstallEventKind::Updated {
                    from_version: Some("1.0".into()),
                },
                EventKind::InstallUpdated,
            ),
            (InstallEventKind::Uninstalled, EventKind::InstallRemoved),
            (
                InstallEventKind::Failed {
                    reason: "1603".into(),
                },
                EventKind::InstallFailed,
            ),
        ];
        for (kind, expected) in cases {
            let draft = from_alert_input(&install(kind, false)).expect("draft");
            assert_eq!(draft.kind, expected);
            assert_eq!(draft.ts_unix_ms, 77);
            assert_eq!(
                draft.source_ref,
                Some(SourceRef::InstallPackage {
                    key: "msi:abc".into()
                })
            );
            assert!(draft.dedup_key.unwrap().ends_with(":msi:abc:2.0"));
        }
        assert_eq!(
            from_alert_input(&install(InstallEventKind::Installed, true)),
            None,
            "hidden packages are not events"
        );
    }
}
