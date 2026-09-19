//! `installs` pillar: install/update/uninstall tracking across Windows
//! (registry, MSI, MSIX, winget/Chocolatey/Scoop attribution - item 2-2) and
//! Linux (dpkg, dnf, pacman, zypper, snap, flatpak, PackageKit, AppImage,
//! rpm-ostree - item 2-3).
//!
//! Shared by two OS items: add OS-specific fields to
//! [`PackageRecord::extra`] rather than editing these types. If a new typed
//! field is unavoidable, append it with `#[serde(default)]` - never reorder
//! or remove existing items.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::{EventQuery, UnixMs};

pub const PILLAR: &str = "installs";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum ReadCommand {
    /// Current merged inventory, optionally limited to one source.
    Inventory {
        source: Option<PackageSourceKind>,
    },
    /// Install/update/uninstall history, newest first.
    Events {
        query: EventQuery,
        source: Option<PackageSourceKind>,
    },
    /// Detected sources and their availability in this privilege mode.
    Capabilities,
    Settings,
    /// Application crashes, hangs and installer failures, newest first.
    Reliability {
        query: EventQuery,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum ConfigureCommand {
    SetSettings(InstallsSettings),
    /// Re-read every source now and diff against the persisted inventory.
    Rescan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum Response {
    Inventory(Vec<PackageRecord>),
    Events(Vec<InstallEvent>),
    Capabilities(InstallsCapabilities),
    Settings(InstallsSettings),
    Ack,
    Reliability(Vec<ReliabilityEvent>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum Topic {
    /// Every new [`InstallEvent`] plus capability changes.
    Events,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum Event {
    Install(Box<InstallEvent>),
    CapabilitiesChanged(InstallsCapabilities),
}

/// Where a package record or event came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum PackageSourceKind {
    WindowsRegistry,
    Msi,
    Msix,
    Winget,
    Chocolatey,
    Scoop,
    Dpkg,
    Dnf,
    Pacman,
    Zypper,
    Snap,
    Flatpak,
    PackageKit,
    AppImage,
    RpmOstree,
    Other(String),
}

impl PackageSourceKind {
    /// Stable lowercase label (store `source` column, key prefixes).
    pub fn label(&self) -> &str {
        match self {
            PackageSourceKind::WindowsRegistry => "registry",
            PackageSourceKind::Msi => "msi",
            PackageSourceKind::Msix => "msix",
            PackageSourceKind::Winget => "winget",
            PackageSourceKind::Chocolatey => "chocolatey",
            PackageSourceKind::Scoop => "scoop",
            PackageSourceKind::Dpkg => "dpkg",
            PackageSourceKind::Dnf => "dnf",
            PackageSourceKind::Pacman => "pacman",
            PackageSourceKind::Zypper => "zypper",
            PackageSourceKind::Snap => "snap",
            PackageSourceKind::Flatpak => "flatpak",
            PackageSourceKind::PackageKit => "packagekit",
            PackageSourceKind::AppImage => "appimage",
            PackageSourceKind::RpmOstree => "rpm-ostree",
            PackageSourceKind::Other(label) => label,
        }
    }
}

/// Dedup/merge key for one logical install. Build it with the constructors
/// so every source normalises the same way.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
#[serde(transparent)]
pub struct PackageKey(pub String);

impl PackageKey {
    /// MSI `ProductCode` (braces and case normalised).
    pub fn product_code(code: &str) -> Self {
        let code = code
            .trim()
            .trim_start_matches('{')
            .trim_end_matches('}')
            .to_ascii_lowercase();
        Self(format!("msi:{code}"))
    }

    /// Normalised `name + publisher` fallback key (Windows registry/EXE).
    pub fn name_publisher(name: &str, publisher: Option<&str>) -> Self {
        Self(format!(
            "np:{}|{}",
            normalise(name),
            publisher.map(normalise).unwrap_or_default()
        ))
    }

    /// Source-scoped package name (Linux package managers, MSIX family name).
    pub fn source_name(source: &PackageSourceKind, name: &str) -> Self {
        Self(format!("{}:{}", source.label(), name.trim()))
    }
}

fn normalise(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum InstallScope {
    System,
    User { user: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub struct PackageRecord {
    pub key: PackageKey,
    pub name: String,
    pub version: Option<String>,
    pub publisher: Option<String>,
    /// Primary (authoritative) source.
    pub source: PackageSourceKind,
    /// Additional attribution labels merged into this record (e.g. winget).
    pub attributions: Vec<PackageSourceKind>,
    pub scope: InstallScope,
    pub install_location: Option<String>,
    pub installed_at_unix_ms: Option<UnixMs>,
    /// `false` for heuristic sources (AppImage) - never merged with managed
    /// package identities.
    pub managed: bool,
    /// Hidden from inventory and events (Windows `SystemComponent` /
    /// `ParentKeyName` update sub-entries).
    pub hidden: bool,
    pub app_identity_id: Option<String>,
    /// OS/source-specific fields (e.g. `uninstall_string`, `arch`,
    /// `repository`), so OS items never need to change this struct.
    pub extra: BTreeMap<String, String>,
    /// Installed size, when the source reports one.
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Most recent install/update event timestamp for this package, or
    /// `None` when only the initial install is known (falls back to
    /// `installed_at_unix_ms` in the UI's default sort - item 6-11).
    #[serde(default)]
    pub last_updated_unix_ms: Option<UnixMs>,
}

impl PackageRecord {
    /// Minimal visible, managed, system-scoped record; fill the rest in.
    pub fn new(key: PackageKey, name: impl Into<String>, source: PackageSourceKind) -> Self {
        Self {
            key,
            name: name.into(),
            version: None,
            publisher: None,
            source,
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum InstallEventKind {
    Installed,
    Updated {
        from_version: Option<String>,
    },
    Uninstalled,
    /// Installer reported failure (e.g. MSI 1603).
    Failed {
        reason: String,
    },
}

impl InstallEventKind {
    pub fn change(&self) -> InstallChangeKind {
        match self {
            InstallEventKind::Installed => InstallChangeKind::Installed,
            InstallEventKind::Updated { .. } => InstallChangeKind::Updated,
            InstallEventKind::Uninstalled => InstallChangeKind::Uninstalled,
            InstallEventKind::Failed { .. } => InstallChangeKind::Failed,
        }
    }
}

/// Payload-free discriminant of [`InstallEventKind`], used by alert rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum InstallChangeKind {
    Installed,
    Updated,
    Uninstalled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum TimestampPrecision {
    /// Time taken from the source (log line, event log, transaction db).
    Exact,
    /// Observed when the change was detected (registry watcher, poll diff).
    Detected,
    /// Found by startup reconciliation; the real time is unknown.
    ApproximateAtStartup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub struct InstallEvent {
    /// Record state after the change (before it, for uninstalls).
    pub package: PackageRecord,
    pub kind: InstallEventKind,
    pub ts_unix_ms: UnixMs,
    pub precision: TimestampPrecision,
    /// Source that detected the change (may differ from `package.source`,
    /// e.g. MSI event log enrichment of a registry diff).
    pub detected_by: PackageSourceKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum SourceAvailability {
    Available,
    Degraded { reason: String },
    Unavailable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub struct SourceStatus {
    pub source: PackageSourceKind,
    pub availability: SourceAvailability,
    /// Live change notifications (watchers/signals) instead of polling.
    pub live_changes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub struct InstallsCapabilities {
    pub sources: Vec<SourceStatus>,
    /// Windows: other users' hives via `HKU` (agent only).
    pub other_users_visible: bool,
    /// Windows Application log crash/hang/installer-failure events are
    /// readable; always `false` on Linux.
    #[serde(default)]
    pub reliability_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub enum ReliabilityKind {
    Crash,
    Hang,
    InstallFailure,
}

/// One application reliability record (Windows Application log).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
pub struct ReliabilityEvent {
    pub kind: ReliabilityKind,
    /// Application or product name as reported by the source.
    pub app_name: String,
    /// `None` when no executable path is known.
    pub app_identity_id: Option<String>,
    pub exe_path: Option<String>,
    pub app_version: Option<String>,
    pub ts_unix_ms: UnixMs,
    /// Event log `EventRecordID`.
    pub source_record_id: u64,
    /// Event log provider (e.g. `Application Error`).
    pub provider: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "installs/"))]
#[serde(default)]
pub struct InstallsSettings {
    pub disabled_sources: Vec<PackageSourceKind>,
    pub reconcile_on_start: bool,
    pub show_hidden: bool,
    /// Directories watched for unmanaged AppImages (Linux).
    pub appimage_watch_dirs: Vec<String>,
}

impl Default for InstallsSettings {
    fn default() -> Self {
        Self {
            disabled_sources: Vec::new(),
            reconcile_on_start: true,
            show_hidden: false,
            appimage_watch_dirs: vec![
                "~/Applications".into(),
                "~/.local/bin".into(),
                "~/Downloads".into(),
            ],
        }
    }
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
        }
    }
}

impl PillarTopic for Topic {
    const PILLAR: &'static str = PILLAR;
    type Event = Event;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::Request;
    use crate::query::test_support::assert_round_trip;
    use crate::query::TimeRange;

    fn record() -> PackageRecord {
        let mut record = PackageRecord::new(
            PackageKey::product_code("{ABC-123}"),
            "Test App",
            PackageSourceKind::Msi,
        );
        record.version = Some("1.2.3".into());
        record.attributions.push(PackageSourceKind::Winget);
        record.scope = InstallScope::User {
            user: "S-1-5-21-1".into(),
        };
        record
            .extra
            .insert("uninstall_string".into(), "msiexec /x".into());
        record.size_bytes = Some(4_096);
        record
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::Capabilities)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, PILLAR);
        let configure =
            Request::from_command(&Command::Configure(ConfigureCommand::Rescan)).unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);
    }

    #[test]
    fn messages_round_trip() {
        let event = InstallEvent {
            package: record(),
            kind: InstallEventKind::Updated {
                from_version: Some("1.0".into()),
            },
            ts_unix_ms: 5,
            precision: TimestampPrecision::ApproximateAtStartup,
            detected_by: PackageSourceKind::WindowsRegistry,
        };
        let capabilities = InstallsCapabilities {
            sources: vec![SourceStatus {
                source: PackageSourceKind::Other("nix".into()),
                availability: SourceAvailability::Degraded {
                    reason: "no agent".into(),
                },
                live_changes: false,
            }],
            other_users_visible: false,
            reliability_available: true,
        };
        let reliability = ReliabilityEvent {
            kind: ReliabilityKind::Hang,
            app_name: "p4v.exe".into(),
            app_identity_id: Some("exe:p4v".into()),
            exe_path: Some(r"C:\p4v.exe".into()),
            app_version: None,
            ts_unix_ms: 9,
            source_record_id: 309_311,
            provider: "Application Hang".into(),
            message: None,
        };
        for command in [
            Command::Read(ReadCommand::Inventory { source: None }),
            Command::Read(ReadCommand::Events {
                query: EventQuery::new(TimeRange::new(0, 1), 10),
                source: Some(PackageSourceKind::Dpkg),
            }),
            Command::Read(ReadCommand::Capabilities),
            Command::Read(ReadCommand::Settings),
            Command::Read(ReadCommand::Reliability {
                query: EventQuery::new(TimeRange::new(0, 1), 10),
            }),
            Command::Configure(ConfigureCommand::SetSettings(InstallsSettings::default())),
            Command::Configure(ConfigureCommand::Rescan),
        ] {
            assert_round_trip(&command);
        }
        for response in [
            Response::Inventory(vec![record()]),
            Response::Events(vec![event.clone()]),
            Response::Capabilities(capabilities.clone()),
            Response::Settings(InstallsSettings::default()),
            Response::Ack,
            Response::Reliability(vec![reliability]),
        ] {
            assert_round_trip(&response);
        }
        assert_round_trip(&Topic::Events);
        assert_round_trip(&Event::Install(Box::new(event)));
        assert_round_trip(&Event::CapabilitiesChanged(capabilities));
    }

    /// The pre-6-11 [`PackageRecord`], which had no `last_updated_unix_ms`.
    #[derive(Serialize)]
    struct LegacyPackageRecord {
        key: PackageKey,
        name: String,
        version: Option<String>,
        publisher: Option<String>,
        source: PackageSourceKind,
        attributions: Vec<PackageSourceKind>,
        scope: InstallScope,
        install_location: Option<String>,
        installed_at_unix_ms: Option<UnixMs>,
        managed: bool,
        hidden: bool,
        app_identity_id: Option<String>,
        extra: BTreeMap<String, String>,
        size_bytes: Option<u64>,
    }

    /// Inventory rows saved before item 6-11 must still load, with the new
    /// field defaulting to "unknown" rather than failing the whole record.
    #[test]
    fn packages_saved_before_last_updated_existed_still_deserialise() {
        let legacy = LegacyPackageRecord {
            key: PackageKey::product_code("{ABC-123}"),
            name: "Test App".into(),
            version: Some("1.2.3".into()),
            publisher: Some("ACME".into()),
            source: PackageSourceKind::Msi,
            attributions: vec![PackageSourceKind::Winget],
            scope: InstallScope::System,
            install_location: None,
            installed_at_unix_ms: Some(1_700_000_000_000),
            managed: true,
            hidden: false,
            app_identity_id: None,
            extra: BTreeMap::new(),
            size_bytes: Some(4_096),
        };
        let encoded = crate::codec::FrameCodec::encode(&legacy).expect("legacy record encodes");
        let record: PackageRecord =
            crate::codec::FrameCodec::decode(&encoded).expect("legacy record decodes");

        assert_eq!(record.last_updated_unix_ms, None);
        assert_eq!(record.installed_at_unix_ms, Some(1_700_000_000_000));
        assert_eq!(record.name, "Test App");
    }

    #[test]
    fn package_keys_normalise() {
        assert_eq!(
            PackageKey::product_code("{ABC-DEF}"),
            PackageKey::product_code(" abc-def ")
        );
        assert_eq!(
            PackageKey::name_publisher("Test  App", Some("ACME Corp")),
            PackageKey::name_publisher("test app", Some("acme  corp"))
        );
        assert_eq!(
            PackageKey::source_name(&PackageSourceKind::Dpkg, "openssl").0,
            "dpkg:openssl"
        );
    }
}
