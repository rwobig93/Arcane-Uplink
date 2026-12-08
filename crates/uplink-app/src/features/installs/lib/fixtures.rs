//! Record builders shared by the installs tests.

use std::collections::BTreeMap;

use uplink_proto::installs::{
    InstallEvent, InstallEventKind, InstallScope, PackageKey, PackageRecord, PackageSourceKind,
    ReliabilityEvent, ReliabilityKind, TimestampPrecision,
};

pub fn package(name: &str) -> PackageRecord {
    PackageRecord {
        key: PackageKey(name.to_owned()),
        name: name.to_owned(),
        version: Some("1.0.0".into()),
        publisher: Some("Acme".into()),
        source: PackageSourceKind::Dpkg,
        attributions: Vec::new(),
        scope: InstallScope::System,
        install_location: None,
        installed_at_unix_ms: None,
        managed: true,
        hidden: false,
        app_identity_id: None,
        extra: BTreeMap::new(),
        size_bytes: None,
        last_updated_unix_ms: None,
        first_noticed_unix_ms: None,
    }
}

pub fn event(kind: InstallEventKind, ts_unix_ms: i64) -> InstallEvent {
    InstallEvent {
        package: package("Widget"),
        kind,
        ts_unix_ms,
        precision: TimestampPrecision::Exact,
        detected_by: PackageSourceKind::Dpkg,
    }
}

pub fn reliability(ts_unix_ms: i64) -> ReliabilityEvent {
    ReliabilityEvent {
        kind: ReliabilityKind::Crash,
        app_name: "Widget".into(),
        app_identity_id: None,
        exe_path: None,
        app_version: None,
        ts_unix_ms,
        source_record_id: 1,
        provider: "Application Error".into(),
        message: None,
        details: BTreeMap::new(),
    }
}
