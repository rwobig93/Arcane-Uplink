//! Maps what the pillars already publish to alerts into [`EventDraft`]s, so
//! the event log is fed without touching the collectors.

use uplink_proto::alerts::{AlertInput, AlertRecord};
use uplink_proto::events::{EventKind, SourceRef};
use uplink_proto::host_changes::{DeviceInfo, FileChangeKind, HostChange};
use uplink_proto::installs::{InstallEvent, InstallEventKind};
use uplink_proto::network::ActivityEvent;
use uplink_proto::reachability::ReachabilityEvent;

use super::EventDraft;
use crate::alerts::is_builtin_rule;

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

/// The draft for a user alert that just fired. Built-in alerts are raised
/// by the events pillar itself, so they never produce an event.
pub fn from_alert_record(record: &AlertRecord) -> Option<EventDraft> {
    if is_builtin_rule(&record.rule_id) {
        return None;
    }
    Some(
        EventDraft::new(
            EventKind::AlertFired,
            record.fired_unix_ms,
            format!("Alert fired: {}", record.rule_id),
            record.context.summary.clone(),
        )
        .with_source_ref(SourceRef::Alert {
            alert_id: record.id,
        })
        .with_dedup_key(format!("alert:{}", record.id)),
    )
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
        .with_dedup_key(dedup);
    if let Some(publisher) = &package.publisher {
        draft = draft.with_details(format!("Publisher: {publisher}"));
    }
    Some(draft)
}

fn describe(name: &str, version: Option<&str>, what: &str) -> String {
    match version {
        Some(version) => format!("{name} {version} {what}"),
        None => format!("{name} {what}"),
    }
}

fn from_network(event: &ActivityEvent) -> Option<EventDraft> {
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
    let mut draft = EventDraft::new(
        EventKind::NetworkFirstSeen,
        *ts_unix_ms,
        format!("New network app: {}", app.display_name),
        format!(
            "{} made its first {} connection, to {target}",
            app.display_name,
            transport.label()
        ),
    )
    .with_source_ref(SourceRef::NetworkApp {
        app_identity_id: app.app_identity_id.clone(),
    })
    .with_dedup_key(format!("net:{}", app.app_identity_id));
    if let Some(path) = &app.exe_path {
        draft = draft.with_details(format!("Executable: {path}"));
    }
    Some(draft)
}

/// Only an endpoint going down opens an incident; recoveries and the
/// per-measurement signals stay in the reachability history.
fn from_reachability(event: &ReachabilityEvent) -> Option<EventDraft> {
    let ReachabilityEvent::EndpointDown {
        target_id,
        ts_unix_ms,
        ..
    } = event
    else {
        return None;
    };
    Some(
        EventDraft::new(
            EventKind::ReachabilityIncident,
            *ts_unix_ms,
            format!("Endpoint down: {target_id}"),
            format!("{target_id} stopped responding"),
        )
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
            "Device removed",
            "was removed",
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
                draft = draft.with_details(format!("Was: {}\nNow: {}", before.name, after.name));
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
            Some(
                EventDraft::new(
                    EventKind::SystemFileChanged,
                    *ts_unix_ms,
                    format!("System file {verb}"),
                    format!("{path} was {verb}"),
                )
                .with_dedup_key(format!("file:{path}:{verb}")),
            )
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
    .with_dedup_key(format!("device:{}:{}", kind.id(), device.id));
    if let Some(details) = &device.details {
        draft = draft.with_details(details.clone());
    }
    draft
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::{IpAddr, Ipv4Addr};

    use uplink_core::collector::CollectorHealth;
    use uplink_proto::alerts::{AlertContext, AlertState, Severity};
    use uplink_proto::events::HardwareClass;
    use uplink_proto::host_changes::DeviceClass;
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

    fn record(rule_id: &str) -> AlertRecord {
        AlertRecord {
            id: 12,
            rule_id: rule_id.into(),
            severity: Severity::Warning,
            state: AlertState::Firing,
            fired_unix_ms: 5_000,
            resolved_unix_ms: None,
            context: AlertContext {
                summary: "CPU above 90%".into(),
                dedup_key: "cpu-hot".into(),
                details: BTreeMap::new(),
            },
            notifications_suppressed: false,
            acknowledged_at_unix_ms: None,
            acknowledged_by: None,
            snoozed_until_unix_ms: None,
        }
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
        assert!(draft.summary.contains("example.test:443"));
        assert_eq!(draft.dedup_key.as_deref(), Some("net:app-1"));
        assert_eq!(
            draft.source_ref,
            Some(SourceRef::NetworkApp {
                app_identity_id: "app-1".into()
            })
        );
    }

    #[test]
    fn bandwidth_crossings_are_not_events() {
        let input = AlertInput::Network(ActivityEvent::BandwidthThresholdCrossed {
            app: app(),
            direction: Direction::Outbound,
            observed_bps: 2.0,
            threshold_bps: 1,
            above: true,
            ts_unix_ms: 1,
        });
        assert_eq!(from_alert_input(&input), None);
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
        let recovered = AlertInput::Reachability(ReachabilityEvent::EndpointRecovered {
            target_id: "gw".into(),
            down_for_ms: 5,
            ts_unix_ms: 10,
        });
        assert_eq!(from_alert_input(&recovered), None);
    }

    #[test]
    fn user_alerts_map_to_alert_fired_and_builtin_ones_do_not() {
        let draft = from_alert_record(&record("cpu-hot")).expect("draft");
        assert_eq!(draft.kind, EventKind::AlertFired);
        assert_eq!(draft.source_ref, Some(SourceRef::Alert { alert_id: 12 }));
        assert_eq!(draft.dedup_key.as_deref(), Some("alert:12"));
        assert_eq!(
            from_alert_record(&record("builtin:events:install_failed")),
            None
        );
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
        assert_eq!(
            changed.details.as_deref(),
            Some("Was: Dell 24\nNow: Dell 27")
        );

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
