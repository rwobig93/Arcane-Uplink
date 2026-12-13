//! MSIX/Store tracking: periodic enumeration via
//! `Windows.Management.Deployment.PackageManager::FindPackagesForUser` is the
//! source of truth (diffed with `common::InventoryDiff`, same as the
//! registry source). The
//! `Microsoft-Windows-AppXDeployment-Server/Operational` event log both wakes
//! the periodic enumeration sooner and (event ID 854, a confirmed "package
//! installed" completion carrying the install path) correlates onto the
//! resulting diff event, the same way [`super::msi_log`] correlates
//! `MsiInstaller` onto registry-diff events. Every other event ID on this
//! channel isn't used: unlike `MsiInstaller`, the full success/update/remove
//! ID set isn't practical to confirm without live install/uninstall traffic
//! during implementation, so the periodic `PackageManager` diff never depends
//! on it.

use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use tokio::sync::Notify;
use uplink_proto::installs::{
    InstallEvent, InstallScope, PackageKey, PackageRecord, PackageSourceKind, SourceAvailability,
    SourceStatus, TimestampPrecision,
};
use uplink_proto::query::UnixMs;
use windows::Management::Deployment::PackageManager;

use crate::error::SourceError;
use crate::installs::common::{ChangeStrategy, PackageIdentity, PackageSource};

use super::eventlog::{self, EventSubscription, RenderedEvent};

pub const CHANNEL: &str = "Microsoft-Windows-AppXDeployment-Server/Operational";
const EVENT_INSTALL_COMPLETE: u32 = 854;

/// One parsed install-complete (854) event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsixEvent {
    pub ts_unix_ms: UnixMs,
    pub path: Option<String>,
}

fn parse_install_event(event: &RenderedEvent) -> Option<MsixEvent> {
    if eventlog::extract_event_id(&event.xml) != Some(EVENT_INSTALL_COMPLETE) {
        return None;
    }
    let ts_unix_ms = eventlog::extract_time_created_unix_ms(&event.xml)?;
    let path = eventlog::extract_named_data(&event.xml, "Path");
    Some(MsixEvent { ts_unix_ms, path })
}

/// Upgrades registry... diff events with matching `msix_events` seen within
/// `window_ms`, the same way [`super::msi_log::correlate`] does for MSI -
/// matched by `install_location` (MSIX diff events always set it) rather
/// than by name, since event 854's `Path` field is a filesystem path, not a
/// display name.
pub fn correlate(
    mut diff_events: Vec<InstallEvent>,
    msix_events: &[MsixEvent],
    window_ms: i64,
) -> Vec<InstallEvent> {
    for diff_event in &mut diff_events {
        if diff_event.package.source != PackageSourceKind::Msix {
            continue;
        }
        let Some(location) = diff_event.package.install_location.as_deref() else {
            continue;
        };
        let best = msix_events
            .iter()
            .filter(|e| (e.ts_unix_ms - diff_event.ts_unix_ms).abs() <= window_ms)
            .filter(|e| {
                e.path
                    .as_deref()
                    .map(|p| p.eq_ignore_ascii_case(location))
                    .unwrap_or(false)
            })
            .min_by_key(|e| (e.ts_unix_ms - diff_event.ts_unix_ms).abs());
        if let Some(event) = best {
            diff_event.ts_unix_ms = event.ts_unix_ms;
            diff_event.precision = TimestampPrecision::Exact;
            diff_event.detected_by = PackageSourceKind::Msix;
        }
    }
    diff_events
}

/// Raw fields read from one enumerated package, kept separate from the live
/// `Package` WinRT object so interpretation into a [`PackageRecord`] is
/// unit-testable without a live system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsixPackageInfo {
    pub name: String,
    pub full_name: String,
    pub family_name: String,
    pub publisher: Option<String>,
    pub version: Option<String>,
    pub install_location: Option<String>,
    pub is_framework: bool,
    pub is_bundle: bool,
    pub is_resource_package: bool,
}

/// Interprets one enumerated package as a [`PackageRecord`]. Framework,
/// bundle and resource packages are kept (for completeness/debugging) but
/// marked `hidden`, mirroring how the registry source hides
/// `SystemComponent` entries - they are plumbing, not user-visible installs.
pub fn parse_package(info: &MsixPackageInfo) -> Option<PackageRecord> {
    if info.name.trim().is_empty() {
        return None;
    }
    let key = PackageKey::source_name(&PackageSourceKind::Msix, &info.family_name);
    let mut record = PackageRecord::new(key, info.name.clone(), PackageSourceKind::Msix);
    record.version = info.version.clone();
    record.publisher = info.publisher.clone();
    record.install_location = info.install_location.clone();
    record.scope = InstallScope::User {
        user: "current".into(),
    };
    record.hidden = info.is_framework || info.is_bundle || info.is_resource_package;
    record
        .extra
        .insert("msix_full_name".into(), info.full_name.clone());
    record
        .extra
        .insert("msix_family_name".into(), info.family_name.clone());
    PackageIdentity::attach(&mut record);
    Some(record)
}

const NOT_IN_THIS_EDITION: &str =
    "the MSIX package manager is not registered on this Windows edition";

/// Whether `PackageManager` cannot be activated because this Windows edition
/// does not register it, which no retry or privilege fixes.
fn package_manager_missing() -> bool {
    matches!(
        PackageManager::new(),
        Err(err) if err.code() == windows::Win32::Foundation::REGDB_E_CLASSNOTREG
    )
}

/// Enumerates every package installed for the current user via
/// `PackageManager::FindPackagesForUser` (empty user SID = current user;
/// works fully unprivileged).
fn enumerate_current_user() -> Result<Vec<MsixPackageInfo>, SourceError> {
    let manager = PackageManager::new().map_err(|err| SourceError::Unavailable(err.to_string()))?;
    let packages = manager
        .FindPackagesByUserSecurityId(&windows::core::HSTRING::new())
        .map_err(|err| SourceError::Unavailable(err.to_string()))?;

    let mut out = Vec::new();
    for package in packages {
        let Ok(id) = package.Id() else { continue };
        let Ok(name) = id.Name() else { continue };
        let full_name = id.FullName().map(|s| s.to_string()).unwrap_or_default();
        let family_name = id.FamilyName().map(|s| s.to_string()).unwrap_or_default();
        let publisher = id.Publisher().ok().map(|s| s.to_string());
        let version = id
            .Version()
            .ok()
            .map(|v| format!("{}.{}.{}.{}", v.Major, v.Minor, v.Build, v.Revision));
        let install_location = package.InstalledPath().ok().map(|s| s.to_string());
        out.push(MsixPackageInfo {
            name: name.to_string(),
            full_name,
            family_name,
            publisher,
            version,
            install_location,
            is_framework: package.IsFramework().unwrap_or(false),
            is_bundle: package.IsBundle().unwrap_or(false),
            is_resource_package: package.IsResourcePackage().unwrap_or(false),
        });
    }
    Ok(out)
}

/// One logical MSIX/Store [`PackageSource`]: periodic `PackageManager`
/// enumeration as the source of truth, woken early by
/// [`AppxLogWatcher`] when possible.
pub struct MsixSource {
    signal: Arc<Notify>,
    _watcher: Option<AppxLogWatcher>,
}

impl MsixSource {
    pub fn new() -> Self {
        let signal = Arc::new(Notify::new());
        let watcher = AppxLogWatcher::start(signal.clone()).ok();
        Self {
            signal,
            _watcher: watcher,
        }
    }

    /// Drains install-complete (854) events seen since the last call, for
    /// [`correlate`] to match onto this cycle's diff events.
    pub fn drain_events(&self) -> Vec<MsixEvent> {
        self._watcher
            .as_ref()
            .map(AppxLogWatcher::drain)
            .unwrap_or_default()
    }
}

impl Default for MsixSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for MsixSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Msix
    }

    fn detect(&self) -> SourceStatus {
        let availability = match enumerate_current_user() {
            Ok(_) => SourceAvailability::Available,
            Err(_) if package_manager_missing() => SourceAvailability::Degraded {
                reason: NOT_IN_THIS_EDITION.into(),
            },
            Err(err) => SourceAvailability::Degraded {
                reason: err.to_string(),
            },
        };
        SourceStatus {
            source: self.kind(),
            availability,
            // Enumeration is always reliable; the event log wake-up is a
            // best-effort latency improvement on top of it.
            live_changes: self._watcher.is_some(),
        }
    }

    fn degraded_by_design(&self) -> bool {
        package_manager_missing()
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Snapshot
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        tokio::task::spawn_blocking(enumerate_current_user)
            .await
            .map_err(|err| SourceError::Io(err.to_string()))?
            .map(|infos| infos.iter().filter_map(parse_package).collect())
    }

    fn change_signal(&self) -> Option<Arc<Notify>> {
        Some(self.signal.clone())
    }
}

/// Subscribes to [`CHANNEL`], buffering parsed install-complete (854) events
/// for [`MsixSource::drain_events`] and notifying `signal` so the backend
/// re-enumerates (and correlates) sooner than its regular poll interval.
struct AppxLogWatcher {
    _subscription: EventSubscription,
    _thread: std::thread::JoinHandle<()>,
    events: Arc<StdMutex<Vec<MsixEvent>>>,
}

impl AppxLogWatcher {
    fn start(signal: Arc<Notify>) -> Result<Self, SourceError> {
        let (subscription, receiver) = EventSubscription::start(CHANNEL, None)?;
        let events: Arc<StdMutex<Vec<MsixEvent>>> = Arc::new(StdMutex::new(Vec::new()));
        let thread_events = events.clone();
        let thread = std::thread::Builder::new()
            .name("installs-msix-appx-log".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    if let Some(parsed) = parse_install_event(&event) {
                        thread_events
                            .lock()
                            .expect("appx event buffer poisoned")
                            .push(parsed);
                        signal.notify_one();
                    }
                }
            })
            .map_err(|err| SourceError::Io(err.to_string()))?;
        Ok(Self {
            _subscription: subscription,
            _thread: thread,
            events,
        })
    }

    fn drain(&self) -> Vec<MsixEvent> {
        std::mem::take(&mut *self.events.lock().expect("appx event buffer poisoned"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str) -> MsixPackageInfo {
        MsixPackageInfo {
            name: name.into(),
            full_name: format!("{name}_1.0.0.0_x64__abcd"),
            family_name: format!("{name}_abcd"),
            ..Default::default()
        }
    }

    #[test]
    fn parses_a_normal_package() {
        let record = parse_package(&info("My App")).unwrap();
        assert_eq!(record.name, "My App");
        assert!(!record.hidden);
        assert_eq!(record.source, PackageSourceKind::Msix);
    }

    #[test]
    fn hides_framework_and_bundle_and_resource_packages() {
        let mut framework = info("Runtime");
        framework.is_framework = true;
        assert!(parse_package(&framework).unwrap().hidden);

        let mut bundle = info("Bundle");
        bundle.is_bundle = true;
        assert!(parse_package(&bundle).unwrap().hidden);

        let mut resource = info("Resources");
        resource.is_resource_package = true;
        assert!(parse_package(&resource).unwrap().hidden);
    }

    #[test]
    fn blank_name_is_skipped() {
        assert!(parse_package(&MsixPackageInfo::default()).is_none());
    }

    #[test]
    fn same_family_name_produces_the_same_key() {
        let a = parse_package(&info("My App")).unwrap();
        let b = parse_package(&info("My App")).unwrap();
        assert_eq!(a.key, b.key);
    }

    #[test]
    fn a_new_version_folder_is_only_an_update() {
        use crate::installs::common::InventoryDiff;
        use uplink_proto::installs::InstallEventKind;

        let mut old = info("My App");
        old.version = Some("1.0.0.0".into());
        old.install_location =
            Some(r"C:\Program Files\WindowsApps\My App_1.0.0.0_x64__abcd".into());
        let mut new = info("My App");
        new.version = Some("1.1.0.0".into());
        new.full_name = "My App_1.1.0.0_x64__abcd".into();
        new.install_location =
            Some(r"C:\Program Files\WindowsApps\My App_1.1.0.0_x64__abcd".into());
        let old = parse_package(&old).unwrap();
        let new = parse_package(&new).unwrap();
        assert_eq!(old.extra["identity"], "msix:my app_abcd");

        let events = InventoryDiff::new().diff(
            &[old],
            &[new],
            1,
            TimestampPrecision::Detected,
            &PackageSourceKind::Msix,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].kind,
            InstallEventKind::Updated {
                from_version: Some("1.0.0.0".into())
            }
        );
    }

    fn install_event(xml: &str) -> RenderedEvent {
        RenderedEvent { xml: xml.into() }
    }

    #[test]
    fn parses_install_complete_event_with_path() {
        let xml = r#"<Event><System><EventID>854</EventID><TimeCreated SystemTime="2024-03-05T10:00:00.0000000Z"/></System><EventData><Data Name="Path">C:\Program Files\WindowsApps\App_1.0.0.0_x64__abcd</Data></EventData></Event>"#;
        let parsed = parse_install_event(&install_event(xml)).unwrap();
        assert_eq!(
            parsed.path.as_deref(),
            Some(r"C:\Program Files\WindowsApps\App_1.0.0.0_x64__abcd")
        );
    }

    #[test]
    fn ignores_non_install_complete_events() {
        let xml = r#"<Event><System><EventID>9000</EventID><TimeCreated SystemTime="2024-03-05T10:00:00.0000000Z"/></System></Event>"#;
        assert!(parse_install_event(&install_event(xml)).is_none());
    }

    fn msix_diff_event(location: &str, ts_unix_ms: i64) -> InstallEvent {
        use uplink_proto::installs::InstallEventKind;
        let mut package = PackageRecord::new(
            PackageKey::source_name(&PackageSourceKind::Msix, "App_abcd"),
            "App",
            PackageSourceKind::Msix,
        );
        package.install_location = Some(location.into());
        InstallEvent {
            package,
            kind: InstallEventKind::Installed,
            ts_unix_ms,
            precision: TimestampPrecision::Detected,
            detected_by: PackageSourceKind::Msix,
        }
    }

    #[test]
    fn correlate_upgrades_matching_install_location() {
        let diff = vec![msix_diff_event(r"C:\WindowsApps\App", 1_000)];
        let events = vec![MsixEvent {
            ts_unix_ms: 1_050,
            path: Some(r"C:\WindowsApps\App".into()),
        }];
        let result = correlate(diff, &events, 5_000);
        assert_eq!(result[0].ts_unix_ms, 1_050);
        assert_eq!(result[0].precision, TimestampPrecision::Exact);
    }

    #[test]
    fn correlate_leaves_unmatched_events_alone() {
        let diff = vec![msix_diff_event(r"C:\WindowsApps\App", 1_000)];
        let events = vec![MsixEvent {
            ts_unix_ms: 1_050,
            path: Some(r"C:\WindowsApps\Other".into()),
        }];
        let result = correlate(diff, &events, 5_000);
        assert_eq!(result[0].precision, TimestampPrecision::Detected);
    }
}
