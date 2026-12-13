//! The demo `installs` pillar: the catalog's packages as an inventory, their
//! install history (including update pairs) and reliability records the
//! likely-cause engine can explain.

use std::collections::BTreeMap;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use uplink_collectors::service::{BackendContext, PillarBackend};
use uplink_proto::error::RemoteError;
use uplink_proto::installs::{
    Command, ConfigureCommand, Event, InstallEvent, InstallEventKind, InstallsCapabilities,
    InstallsSettings, PackageKey, PackageRecord, PackageSourceKind, ReadCommand, ReliabilityEvent,
    ReliabilityKind, Response, SourceAvailability, SourceStatus, TimestampPrecision, Topic,
};
use uplink_proto::query::EventQuery;

use super::catalog::{DemoPackage, APPS, PACKAGES};
use super::stream::idle;
use super::DemoClock;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

fn source_kind(label: &str) -> PackageSourceKind {
    match label {
        "winget" => PackageSourceKind::Winget,
        "msi" => PackageSourceKind::Msi,
        "msix" => PackageSourceKind::Msix,
        "chocolatey" => PackageSourceKind::Chocolatey,
        "scoop" => PackageSourceKind::Scoop,
        _ => PackageSourceKind::WindowsRegistry,
    }
}

fn record(package: &DemoPackage, now: i64) -> PackageRecord {
    let source = source_kind(package.source);
    let mut record = PackageRecord::new(
        PackageKey::name_publisher(package.name, Some(package.publisher)),
        package.name,
        source,
    );
    record.version = Some(package.version.to_owned());
    record.publisher = Some(package.publisher.to_owned());
    record.install_location = Some(package.folder.to_owned());
    record.installed_at_unix_ms = Some(now - package.installed_days_ago * DAY_MS);
    record.first_noticed_unix_ms = record.installed_at_unix_ms;
    record.last_updated_unix_ms = package.updated_hours_ago.map(|hours| now - hours * HOUR_MS);
    record.size_bytes = Some(package.size_mb * 1_048_576);
    record.app_identity_id = package.app.map(|index| APPS[index].id.to_owned());
    record.extra = BTreeMap::from([
        ("arch".to_owned(), "x64".to_owned()),
        (
            "uninstall_string".to_owned(),
            format!(r#""{}\uninstall.exe""#, package.folder),
        ),
    ]);
    record
}

fn event(
    package: PackageRecord,
    kind: InstallEventKind,
    ts: i64,
    detected_by: PackageSourceKind,
) -> InstallEvent {
    InstallEvent {
        package,
        kind,
        ts_unix_ms: ts,
        precision: TimestampPrecision::Detected,
        detected_by,
    }
}

/// The install history, newest first.
pub fn install_events(now: i64) -> Vec<InstallEvent> {
    let mut events = Vec::new();
    for package in &PACKAGES {
        let record = record(package, now);
        let detected_by = record.source.clone();
        if let (Some(previous), Some(hours)) = (package.previous, package.updated_hours_ago) {
            events.push(event(
                record.clone(),
                InstallEventKind::Updated {
                    from_version: Some(previous.to_owned()),
                },
                now - hours * HOUR_MS,
                detected_by.clone(),
            ));
        }
        if package.installed_days_ago <= 30 {
            events.push(event(
                record,
                InstallEventKind::Installed,
                now - package.installed_days_ago * DAY_MS,
                detected_by,
            ));
        }
    }
    let mut legacy = PackageRecord::new(
        PackageKey::name_publisher("Tailspin Legacy Uploader", Some("Tailspin Toys")),
        "Tailspin Legacy Uploader",
        PackageSourceKind::WindowsRegistry,
    );
    legacy.version = Some("1.9.0".to_owned());
    legacy.publisher = Some("Tailspin Toys".to_owned());
    events.push(event(
        legacy,
        InstallEventKind::Uninstalled,
        now - 4 * DAY_MS,
        PackageSourceKind::WindowsRegistry,
    ));
    let mut driver = PackageRecord::new(
        PackageKey::name_publisher("Contoso Graphics Driver", Some("Contoso Ltd")),
        "Contoso Graphics Driver",
        PackageSourceKind::WindowsRegistry,
    );
    driver.version = Some("555.01".to_owned());
    driver.publisher = Some("Contoso Ltd".to_owned());
    events.push(event(
        driver,
        InstallEventKind::Failed {
            reason: "Installer exited with code 1603".to_owned(),
        },
        now - 6 * HOUR_MS,
        PackageSourceKind::WindowsRegistry,
    ));
    events.sort_by_key(|event| std::cmp::Reverse(event.ts_unix_ms));
    events
}

struct Reliability<'a> {
    kind: ReliabilityKind,
    app: &'a str,
    app_id: Option<&'a str>,
    exe: Option<&'a str>,
    version: Option<&'a str>,
    hours_ago: i64,
    provider: &'a str,
    message: Option<&'a str>,
    details: &'a [(&'a str, &'a str)],
}

impl Reliability<'_> {
    fn build(&self, now: i64, record_id: u64) -> ReliabilityEvent {
        ReliabilityEvent {
            kind: self.kind,
            app_name: self.app.to_owned(),
            app_identity_id: self.app_id.map(str::to_owned),
            exe_path: self.exe.map(str::to_owned),
            app_version: self.version.map(str::to_owned),
            ts_unix_ms: now - self.hours_ago * HOUR_MS,
            source_record_id: 410_000 + record_id,
            provider: self.provider.to_owned(),
            message: self.message.map(str::to_owned),
            details: self
                .details
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }
}

/// Reliability records, newest first.
pub fn reliability_events(now: i64) -> Vec<ReliabilityEvent> {
    let rows = [
        Reliability {
            kind: ReliabilityKind::InstallFailure,
            app: "Contoso Graphics Driver",
            app_id: None,
            exe: None,
            version: Some("555.01"),
            hours_ago: 6,
            provider: "MsiInstaller",
            message: Some("Product: Contoso Graphics Driver -- Installation failed. Error 1603"),
            details: &[("Error code", "1603")],
        },
        Reliability {
            kind: ReliabilityKind::Crash,
            app: "woodgrove-build.exe",
            app_id: Some("exe:woodgrove-build"),
            exe: Some(r"C:\Program Files\Woodgrove\Build\woodgrove-build.exe"),
            version: Some("7.4.0"),
            hours_ago: 9,
            provider: "Application Error",
            message: None,
            details: &[
                ("Exception code", "0xc0000005"),
                (
                    "Faulting module",
                    r"C:\Program Files\Woodgrove\Build\native\wg-compiler.dll",
                ),
                ("Fault offset", "0x000000000012a4f0"),
            ],
        },
        Reliability {
            kind: ReliabilityKind::Crash,
            app: "northwind-editor.exe",
            app_id: Some("exe:northwind-editor"),
            exe: Some(r"C:\Program Files\Northwind\Editor\northwind-editor.exe"),
            version: Some("4.9.1"),
            hours_ago: 20,
            provider: "Application Error",
            message: None,
            details: &[
                ("Exception code", "0xc0000005"),
                ("Faulting module", r"C:\Windows\System32\ntdll.dll"),
                ("Fault offset", "0x000000000009f1c4"),
            ],
        },
        Reliability {
            kind: ReliabilityKind::Hang,
            app: "contoso-browser.exe",
            app_id: Some("exe:contoso-browser"),
            exe: Some(r"C:\Program Files\Contoso\Browser\contoso-browser.exe"),
            version: Some("128.0.2"),
            hours_ago: 40,
            provider: "Application Hang",
            message: None,
            details: &[(
                "Faulting module",
                r"C:\Program Files\Contoso\Graphics\contoso-gfx.dll",
            )],
        },
        Reliability {
            kind: ReliabilityKind::ServiceFailure,
            app: "TailspinSync",
            app_id: Some("exe:tailspin-sync"),
            exe: Some(r"C:\Program Files\Tailspin\Sync\tailspin-sync.exe"),
            version: None,
            hours_ago: 55,
            provider: "Service Control Manager",
            message: Some("The Tailspin Sync service terminated unexpectedly."),
            details: &[("Error code", "0x80070005")],
        },
        Reliability {
            kind: ReliabilityKind::OutOfMemory,
            app: "proseware-db.exe",
            app_id: Some("exe:proseware-db"),
            exe: Some(r"C:\Program Files\Proseware\Database\proseware-db.exe"),
            version: Some("15.2"),
            hours_ago: 70,
            provider: "Resource-Exhaustion-Detector",
            message: Some("Windows successfully diagnosed a low virtual memory condition."),
            details: &[],
        },
        Reliability {
            kind: ReliabilityKind::UpdateFailure,
            app: "2025-01 Cumulative Update for Windows 11",
            app_id: None,
            exe: None,
            version: None,
            hours_ago: 96,
            provider: "Windows Update Client",
            message: None,
            details: &[("Error code", "0x80070005")],
        },
        Reliability {
            kind: ReliabilityKind::SystemCrash,
            app: "Windows",
            app_id: None,
            exe: None,
            version: None,
            hours_ago: 130,
            provider: "BugCheck",
            message: None,
            details: &[("Bugcheck code", "0x00000133")],
        },
        Reliability {
            kind: ReliabilityKind::UnexpectedShutdown,
            app: "Windows",
            app_id: None,
            exe: None,
            version: None,
            hours_ago: 131,
            provider: "Kernel-Power",
            message: Some("The system has rebooted without cleanly shutting down first."),
            details: &[("Bugcheck code", "0x00000133")],
        },
    ];
    rows.iter()
        .enumerate()
        .map(|(index, row)| row.build(now, index as u64))
        .collect()
}

fn capabilities() -> InstallsCapabilities {
    let live = |source: PackageSourceKind, live_changes| SourceStatus {
        source,
        availability: SourceAvailability::Available,
        live_changes,
    };
    InstallsCapabilities {
        sources: vec![
            live(PackageSourceKind::WindowsRegistry, true),
            live(PackageSourceKind::Msi, true),
            live(PackageSourceKind::Msix, true),
            live(PackageSourceKind::Winget, false),
            live(PackageSourceKind::Chocolatey, false),
            live(PackageSourceKind::Scoop, false),
        ],
        other_users_visible: true,
        reliability_available: true,
    }
}

fn within<T>(rows: Vec<T>, query: &EventQuery, ts: impl Fn(&T) -> i64) -> Vec<T> {
    rows.into_iter()
        .filter(|row| query.range.contains(ts(row)))
        .take(query.effective_limit() as usize)
        .collect()
}

pub struct DemoInstalls {
    clock: DemoClock,
    settings: Mutex<InstallsSettings>,
}

impl DemoInstalls {
    pub fn new(clock: DemoClock) -> Self {
        Self {
            clock,
            settings: Mutex::new(InstallsSettings::default()),
        }
    }
}

#[async_trait]
impl PillarBackend for DemoInstalls {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        _ctx: &BackendContext,
    ) -> Result<Response, RemoteError> {
        let now = self.clock.now_ms();
        match command {
            Command::Read(ReadCommand::Inventory { source }) => Ok(Response::Inventory(
                PACKAGES
                    .iter()
                    .map(|package| record(package, now))
                    .filter(|record| {
                        source
                            .as_ref()
                            .is_none_or(|wanted| &record.source == wanted)
                    })
                    .collect(),
            )),
            Command::Read(ReadCommand::Events { query, source }) => Ok(Response::Events(within(
                install_events(now)
                    .into_iter()
                    .filter(|event| {
                        source
                            .as_ref()
                            .is_none_or(|wanted| &event.package.source == wanted)
                    })
                    .collect(),
                &query,
                |event| event.ts_unix_ms,
            ))),
            Command::Read(ReadCommand::Capabilities) => Ok(Response::Capabilities(capabilities())),
            Command::Read(ReadCommand::Settings) => {
                Ok(Response::Settings(self.settings.lock().clone()))
            }
            Command::Read(ReadCommand::Reliability { query }) => Ok(Response::Reliability(within(
                reliability_events(now),
                &query,
                |event| event.ts_unix_ms,
            ))),
            Command::Configure(ConfigureCommand::SetSettings(settings)) => {
                *self.settings.lock() = settings;
                Ok(Response::Ack)
            }
            Command::Configure(ConfigureCommand::Rescan) => Ok(Response::Ack),
        }
    }

    async fn subscribe(
        &self,
        _topic: Topic,
        _ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        Ok(idle())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::installs::InstallScope;

    #[test]
    fn updates_come_in_old_to_new_pairs() {
        let events = install_events(1_700_000_000_000);
        let updates: Vec<_> = events
            .iter()
            .filter(|event| matches!(event.kind, InstallEventKind::Updated { .. }))
            .collect();
        assert!(updates.len() >= 3);
        assert!(events
            .windows(2)
            .all(|pair| pair[0].ts_unix_ms >= pair[1].ts_unix_ms));
    }

    #[test]
    fn the_install_scope_is_system() {
        assert_eq!(record(&PACKAGES[0], 0).scope, InstallScope::System);
    }
}
