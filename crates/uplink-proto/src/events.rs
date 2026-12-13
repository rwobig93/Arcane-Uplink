//! `events` pillar: the unified event log - what changed on this machine
//! (installs, first-seen network apps, devices, hardware, system files,
//! agent versions), recorded once machine-wide with a per-kind enable flag
//! and [`Criticality`].
//!
//! Read state is per user, never machine-wide: [`ReadCommand::UnreadCount`],
//! [`EventListQuery::unread_only`], [`EventRecord::read`] and the mark
//! commands always refer to the calling user, whom the agent identifies from
//! the IPC peer's OS credentials. No message carries a user field, so a
//! client cannot read or change another user's state. [`EventSettings`] are
//! machine-wide.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::{TimeRange, UnixMs, MAX_EVENTS_LIMIT};

pub const PILLAR: &str = "events";

/// Upper bound on ids in one [`ConfigureCommand::MarkRead`] or
/// [`ConfigureCommand::MarkUnread`].
pub const MAX_MARK_READ_IDS: usize = MAX_EVENTS_LIMIT as usize;

/// Upper bound on entries in each [`SystemFileWatch`] list.
pub const MAX_WATCH_PATHS: usize = 64;

/// Upper bound on characters in one [`SystemFileWatch`] entry.
pub const MAX_WATCH_PATH_CHARS: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// Events newest first, with `read` filled in for the calling user.
    List(EventListQuery),
    /// Unread rows at [`Criticality::Event`] or above for the calling user.
    UnreadCount,
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    /// Marks these events read for the calling user only.
    MarkRead { ids: Vec<i64> },
    /// Marks every event with `id <= up_to_id` read for the calling user
    /// only. The id is the newest one the user saw when they clicked, so
    /// events appended after the click stay unread.
    MarkAllRead { up_to_id: i64 },
    /// Machine-wide; refused unless [`EventSettings::validate`] passes. Sets
    /// the kinds, the throughput thresholds, the first-seen options and the
    /// app exclusions only: a request whose
    /// `system_files` differ from the stored ones, or that turns
    /// [`EventKind::SystemFileChanged`] off or lowers it, is refused with
    /// `BadRequest`; those changes go through [`Self::SetWatchPaths`].
    SetSettings(EventSettings),
    /// Machine-wide and privileged: the system-file watch and the
    /// [`EventKind::SystemFileChanged`] setting. Responds with the stored
    /// [`EventSettings`].
    SetWatchPaths(WatchGuard),
    /// Marks these events unread for the calling user only; `Log` events
    /// stay read.
    MarkUnread { ids: Vec<i64> },
}

impl ConfigureCommand {
    /// Whether this command marks `record` read for the user who sends it.
    pub fn marks_read(&self, record: &EventRecord) -> bool {
        match self {
            ConfigureCommand::MarkRead { ids } => ids.contains(&record.id),
            ConfigureCommand::MarkAllRead { up_to_id } => record.id <= *up_to_id,
            ConfigureCommand::MarkUnread { .. }
            | ConfigureCommand::SetSettings(_)
            | ConfigureCommand::SetWatchPaths(_) => false,
        }
    }
}

/// Payload of [`ConfigureCommand::SetWatchPaths`]. A field left `None` (or
/// absent on the wire) keeps the stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchGuard {
    /// Replaces [`EventSettings::system_files`]; validated like
    /// [`EventSettings::validate`].
    pub system_files: Option<SystemFileWatch>,
    /// Replaces the [`EventKind::SystemFileChanged`] entry of
    /// [`EventSettings::kinds`].
    pub system_file_changed: Option<KindSetting>,
}

impl WatchGuard {
    /// `current` with this guard's fields applied.
    pub fn applied_to(&self, current: &EventSettings) -> EventSettings {
        let mut settings = current.clone();
        if let Some(system_files) = &self.system_files {
            settings.system_files = system_files.clone();
        }
        if let Some(setting) = self.system_file_changed {
            settings.kinds.insert(EventKind::SystemFileChanged, setting);
        }
        settings
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Events(Vec<EventRecord>),
    UnreadCount(u32),
    Settings(EventSettings),
    Ack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Topic {
    /// Every recorded event, plus [`Event::ReadStateChanged`] when the
    /// subscriber's own user changes read state.
    Stream,
    /// The subscribing user's unread count: the current value on subscribe,
    /// then each change.
    UnreadCount,
}

/// Boxing `Appended` would change every construction and match site for a
/// message that is allocated once per recorded event.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Appended(EventRecord),
    UnreadCount(u32),
    /// The subscriber's user marked events read or unread (possibly from
    /// another session); listed rows' `read` flags may be stale.
    ReadStateChanged,
}

/// [`ReadCommand::List`] filter. Empty `kinds` means every kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventListQuery {
    pub range: TimeRange,
    pub limit: u32,
    #[serde(default)]
    pub kinds: Vec<EventKind>,
    #[serde(default)]
    pub min_criticality: Option<Criticality>,
    /// Only rows unread by the calling user (never `Log` rows).
    #[serde(default)]
    pub unread_only: bool,
    /// Keyset paging: only rows with a smaller id.
    #[serde(default)]
    pub before_id: Option<i64>,
}

impl EventListQuery {
    /// Every event in `range`, newest first, at most `limit` rows.
    pub fn new(range: TimeRange, limit: u32) -> Self {
        Self {
            range,
            limit,
            kinds: Vec::new(),
            min_criticality: None,
            unread_only: false,
            before_id: None,
        }
    }

    /// `limit` clamped to `1..=MAX_EVENTS_LIMIT`.
    pub fn effective_limit(&self) -> u32 {
        self.limit.clamp(1, MAX_EVENTS_LIMIT)
    }
}

/// What an event is about. Serialised as a stable string id (see
/// [`EventKind::id`]) in every format, so it can key a JSON object and a
/// store column alike; ids this build does not know decode as
/// [`EventKind::Other`] instead of failing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EventKind {
    NetworkFirstSeen,
    /// First connection of an app that is a service.
    NetworkServiceFirstSeen,
    /// One app's combined throughput rose above [`ThroughputWatch`].
    NetworkThroughput,
    InstallAdded,
    InstallUpdated,
    InstallRemoved,
    InstallFailed,
    AgentUpdateAvailable,
    AgentVersionChanged,
    SystemFileChanged,
    DeviceAdded,
    DeviceRemoved,
    HardwareChanged(HardwareClass),
    ReachabilityIncident,
    /// The Arcane Uplink service itself changed: lifecycle, a lost app
    /// connection or a degraded part. See [`field::SERVICE_STATUS`].
    AgentServiceChanged,
    /// A privileged entity action Arcane Uplink performed for someone (end
    /// a process, control a service, delete). See [`field::ACTION`].
    EntityAction,
    /// A kind from a newer agent or source, carried by its raw id.
    Other(String),
}

/// Hardware class of an [`EventKind::HardwareChanged`] event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HardwareClass {
    Gpu,
    Disk,
    Nic,
    Monitor,
    Ram,
}

impl HardwareClass {
    pub const ALL: [HardwareClass; 5] = [
        HardwareClass::Gpu,
        HardwareClass::Disk,
        HardwareClass::Nic,
        HardwareClass::Monitor,
        HardwareClass::Ram,
    ];

    /// Stable lowercase id, the suffix of `hardware_changed.<class>`.
    pub fn id(self) -> &'static str {
        match self {
            HardwareClass::Gpu => "gpu",
            HardwareClass::Disk => "disk",
            HardwareClass::Nic => "nic",
            HardwareClass::Monitor => "monitor",
            HardwareClass::Ram => "ram",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.id() == id)
    }
}

const HARDWARE_CHANGED_PREFIX: &str = "hardware_changed.";

impl EventKind {
    /// Every kind this build defines (each hardware class separately), in
    /// declaration order. Excludes [`EventKind::Other`].
    pub fn known() -> Vec<EventKind> {
        let mut kinds = vec![
            EventKind::NetworkFirstSeen,
            EventKind::NetworkServiceFirstSeen,
            EventKind::NetworkThroughput,
            EventKind::InstallAdded,
            EventKind::InstallUpdated,
            EventKind::InstallRemoved,
            EventKind::InstallFailed,
            EventKind::AgentUpdateAvailable,
            EventKind::AgentVersionChanged,
            EventKind::SystemFileChanged,
            EventKind::DeviceAdded,
            EventKind::DeviceRemoved,
        ];
        kinds.extend(HardwareClass::ALL.map(EventKind::HardwareChanged));
        kinds.push(EventKind::ReachabilityIncident);
        kinds.push(EventKind::AgentServiceChanged);
        kinds.push(EventKind::EntityAction);
        kinds
    }

    /// Stable wire and storage id. Never rename an existing id.
    pub fn id(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            EventKind::NetworkFirstSeen => "network_first_seen",
            EventKind::NetworkServiceFirstSeen => "network_service_first_seen",
            EventKind::NetworkThroughput => "network_throughput",
            EventKind::InstallAdded => "install_added",
            EventKind::InstallUpdated => "install_updated",
            EventKind::InstallRemoved => "install_removed",
            EventKind::InstallFailed => "install_failed",
            EventKind::AgentUpdateAvailable => "agent_update_available",
            EventKind::AgentVersionChanged => "agent_version_changed",
            EventKind::SystemFileChanged => "system_file_changed",
            EventKind::DeviceAdded => "device_added",
            EventKind::DeviceRemoved => "device_removed",
            EventKind::HardwareChanged(class) => {
                return Cow::Owned(format!("{HARDWARE_CHANGED_PREFIX}{}", class.id()))
            }
            EventKind::ReachabilityIncident => "reachability_incident",
            EventKind::AgentServiceChanged => "agent_service_changed",
            EventKind::EntityAction => "entity_action",
            EventKind::Other(id) => return Cow::Owned(id.clone()),
        })
    }

    /// Inverse of [`EventKind::id`]; unknown ids become [`EventKind::Other`],
    /// and an `Other` carrying a known id decodes as that known kind.
    pub fn from_id(id: &str) -> Self {
        match id {
            "network_first_seen" => EventKind::NetworkFirstSeen,
            "network_service_first_seen" => EventKind::NetworkServiceFirstSeen,
            "network_throughput" => EventKind::NetworkThroughput,
            "install_added" => EventKind::InstallAdded,
            "install_updated" => EventKind::InstallUpdated,
            "install_removed" => EventKind::InstallRemoved,
            "install_failed" => EventKind::InstallFailed,
            "agent_update_available" => EventKind::AgentUpdateAvailable,
            "agent_version_changed" => EventKind::AgentVersionChanged,
            "system_file_changed" => EventKind::SystemFileChanged,
            "device_added" => EventKind::DeviceAdded,
            "device_removed" => EventKind::DeviceRemoved,
            "reachability_incident" => EventKind::ReachabilityIncident,
            "agent_service_changed" => EventKind::AgentServiceChanged,
            "entity_action" => EventKind::EntityAction,
            other => other
                .strip_prefix(HARDWARE_CHANGED_PREFIX)
                .and_then(HardwareClass::from_id)
                .map(EventKind::HardwareChanged)
                .unwrap_or_else(|| EventKind::Other(other.to_string())),
        }
    }

    /// The kind of entity events of this kind are about and may be excluded
    /// by, or `None` when the kind has no excludable entity. System file
    /// changed never has one, since silencing it needs elevation.
    pub fn exclusion_subject(&self) -> Option<ExclusionSubject> {
        match self {
            EventKind::NetworkFirstSeen | EventKind::NetworkThroughput => {
                Some(ExclusionSubject::App)
            }
            EventKind::NetworkServiceFirstSeen => Some(ExclusionSubject::Service),
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => Some(ExclusionSubject::Package),
            EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => {
                Some(ExclusionSubject::Device)
            }
            EventKind::ReachabilityIncident => Some(ExclusionSubject::Target),
            EventKind::AgentServiceChanged => Some(ExclusionSubject::Component),
            EventKind::AgentUpdateAvailable
            | EventKind::AgentVersionChanged
            | EventKind::SystemFileChanged
            | EventKind::EntityAction
            | EventKind::Other(_) => None,
        }
    }

    /// Whether [`EventSettings::exclusions`] may hold entries for this kind.
    pub fn supports_exclusions(&self) -> bool {
        self.exclusion_subject().is_some()
    }
}

/// What an exclusion of an event kind names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExclusionSubject {
    App,
    Service,
    Package,
    Device,
    Target,
    Component,
}

impl ExclusionSubject {
    /// Lowercase noun for user-facing text ("Exclude app Foo").
    pub fn noun(self) -> &'static str {
        match self {
            ExclusionSubject::App => "app",
            ExclusionSubject::Service => "service",
            ExclusionSubject::Package => "package",
            ExclusionSubject::Device => "device",
            ExclusionSubject::Target => "target",
            ExclusionSubject::Component => "component",
        }
    }
}

/// The entity an event is about, as derived by [`ExclusionKey::of`]. The
/// agent derives it from a draft and the app from the stored record, so both
/// sides match on the same `key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionKey {
    /// Opaque stable identifier, the match key of [`EntityExclusion`].
    pub key: String,
    /// Name to show; falls back to the key.
    pub label: String,
    /// Extra display fact such as a program path.
    pub detail: Option<String>,
}

impl ExclusionKey {
    /// The entity an event of `kind` is about. `None` when the kind has no
    /// excludable entity or the event carries no entity (for example a
    /// service lifecycle change, which is not about one component).
    pub fn of(
        kind: &EventKind,
        source_ref: Option<&SourceRef>,
        fields: &[EventField],
    ) -> Option<Self> {
        let value = |name: &str| {
            fields
                .iter()
                .find(|entry| entry.key == name)
                .map(|entry| entry.value.trim())
                .filter(|value| !value.is_empty())
        };
        let named = |key: &str, name: Option<&str>, detail: Option<&str>| Self {
            key: key.to_owned(),
            label: name.unwrap_or(key).to_owned(),
            detail: detail.map(str::to_owned),
        };
        match kind.exclusion_subject()? {
            ExclusionSubject::App | ExclusionSubject::Service => {
                let id = match source_ref {
                    Some(SourceRef::NetworkApp { app_identity_id }) => app_identity_id.as_str(),
                    _ => value(field::APP_ID)?,
                };
                let exe_path = value(field::EXE_PATH);
                let name = value(field::APP_NAME).or_else(|| exe_path.and_then(file_name));
                Some(named(id, name, exe_path))
            }
            ExclusionSubject::Package => {
                let key = match source_ref {
                    Some(SourceRef::InstallPackage { key }) => key.as_str(),
                    _ => return None,
                };
                Some(named(key, value(field::PACKAGE_NAME), None))
            }
            ExclusionSubject::Device => {
                let id = match source_ref {
                    Some(SourceRef::Device { device_id }) => device_id.as_str(),
                    _ => value(field::DEVICE_ID)?,
                };
                Some(named(id, value(field::DEVICE_NAME), None))
            }
            ExclusionSubject::Target => {
                let id = match source_ref {
                    Some(SourceRef::ReachabilityTarget { target_id }) => target_id.as_str(),
                    _ => value(field::TARGET)?,
                };
                Some(named(id, value(field::TARGET), None))
            }
            ExclusionSubject::Component => {
                let health = matches!(value(field::SERVICE_STATUS), Some("degraded" | "recovered"));
                let component = value(field::COMPONENT)?;
                health.then(|| named(component, None, None))
            }
        }
        .filter(|found| !found.key.is_empty())
    }

    /// The settings entry that excludes this entity.
    pub fn into_exclusion(self) -> EntityExclusion {
        EntityExclusion::new(self.key, self.label, self.detail)
    }
}

/// The last component of a Windows or Unix path.
fn file_name(path: &str) -> Option<&str> {
    path.rsplit(['\\', '/']).next().filter(|name| !name.is_empty())
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id())
    }
}

impl Serialize for EventKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.id())
    }
}

impl<'de> Deserialize<'de> for EventKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = Cow::<'de, str>::deserialize(deserializer)?;
        Ok(EventKind::from_id(&id))
    }
}

/// Refusal for turning System file changed off or lowering its criticality
/// without an elevated token. Shared so clients can recognise the reason.
pub const NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES: &str =
    "turning off System file changed or lowering its criticality hides changes to watched \
     system files and requires an elevated administrator token";

/// How loudly an event is surfaced. Ordered `Log < Event < Notify < Alert`.
///
/// - `Log`: recorded only; never unread.
/// - `Event`: recorded, counts as unread.
/// - `Notify`: recorded, counts as unread, desktop notification.
/// - `Alert`: recorded, counts as unread, raised as a built-in alert (which
///   brings its own desktop notification).
///
/// The wire and stored settings carry the variant name; the store keeps the
/// discriminant. Protocol version 2 added `Notify`: before it, `Event` also
/// meant a desktop notification (see [`EventSettings::schema_version`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Criticality {
    Log = 0,
    Event = 1,
    Notify = 2,
    Alert = 3,
}

impl Criticality {
    /// Every level, lowest first.
    pub const ALL: [Criticality; 4] = [
        Criticality::Log,
        Criticality::Event,
        Criticality::Notify,
        Criticality::Alert,
    ];

    /// Whether rows of this criticality can be unread.
    pub fn tracks_read_state(self) -> bool {
        self >= Criticality::Event
    }
}

/// One recorded event. `read` is computed for the calling user and is always
/// `true` for `Log` rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: i64,
    pub ts_unix_ms: UnixMs,
    pub kind: EventKind,
    pub criticality: Criticality,
    pub title: String,
    pub summary: String,
    pub details: Option<String>,
    pub source_ref: Option<SourceRef>,
    pub dedup_key: Option<String>,
    pub read: bool,
    /// Structured troubleshooting facts, keyed by [`field`] constants.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<EventField>,
    /// Absolute local path of the file or directory the event concerns;
    /// never a URL or UNC path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// One labelled fact on an event. Keys are the stable snake_case [`field`]
/// constants; the UI maps them to labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventField {
    pub key: String,
    pub value: String,
}

impl EventField {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// Limits on [`EventRecord::fields`] and [`EventRecord::path`], enforced
/// where events are built.
pub mod limits {
    /// Most fields one event carries; extras are dropped.
    pub const MAX_FIELDS: usize = 32;
    /// Longest field key in bytes; longer keys are dropped with their field.
    pub const MAX_FIELD_KEY_BYTES: usize = 48;
    /// Longest field value in bytes; longer values are cut on a character
    /// boundary and end in `...`.
    pub const MAX_FIELD_VALUE_BYTES: usize = 2048;
    /// Longest path in bytes; longer paths are dropped.
    pub const MAX_PATH_BYTES: usize = 4096;
}

/// Stable [`EventField::key`] values shared by the agent adapters and the UI.
pub mod field {
    pub const EXE_PATH: &str = "exe_path";
    pub const PID: &str = "pid";
    pub const PARENT: &str = "parent";
    pub const SERVICES: &str = "services";
    pub const SYSTEMD_UNIT: &str = "systemd_unit";
    pub const REMOTE_IP: &str = "remote_ip";
    pub const REMOTE_PORT: &str = "remote_port";
    pub const REMOTE_HOST: &str = "remote_host";
    pub const HOST_SOURCE: &str = "host_source";
    pub const COUNTRY: &str = "country";
    pub const ASN: &str = "asn";
    pub const TRANSPORT: &str = "transport";
    pub const APP_ID: &str = "app_id";
    pub const PACKAGE_VERSION: &str = "package_version";
    pub const FROM_VERSION: &str = "from_version";
    pub const PUBLISHER: &str = "publisher";
    pub const INSTALL_LOCATION: &str = "install_location";
    pub const PACKAGE_SOURCE: &str = "package_source";
    pub const SCOPE: &str = "scope";
    pub const SIZE_BYTES: &str = "size_bytes";
    pub const ARCH: &str = "arch";
    pub const UNINSTALL_STRING: &str = "uninstall_string";
    pub const REPOSITORY: &str = "repository";
    pub const DETECTED_BY: &str = "detected_by";
    pub const FAILURE_REASON: &str = "failure_reason";
    pub const TARGET: &str = "target";
    pub const CONSECUTIVE_FAILURES: &str = "consecutive_failures";
    pub const BLAMED_HOP: &str = "blamed_hop";
    pub const SEVERITY: &str = "severity";
    pub const STATE: &str = "state";
    pub const DEVICE_CLASS: &str = "device_class";
    pub const DEVICE_ID: &str = "device_id";
    pub const FILE_PATH: &str = "file_path";
    pub const CHANGE: &str = "change";
    pub const RELEASE_URL: &str = "release_url";
    pub const PUB_DATE: &str = "pub_date";
    pub const ASSET: &str = "asset";
    pub const THRESHOLD_MBPS: &str = "threshold_mbps";
    pub const OBSERVED_MBPS: &str = "observed_mbps";
    pub const DIRECTION: &str = "direction";
    pub const RULE_ID: &str = "rule_id";
    pub const WAS: &str = "was";
    pub const NOW: &str = "now";
    pub const VERSION: &str = "version";
    pub const CURRENT_VERSION: &str = "current_version";
    pub const NOTES: &str = "notes";
    /// What changed for an `agent_service_changed` event; one of
    /// [`SERVICE_STATUSES`].
    pub const SERVICE_STATUS: &str = "service_status";
    /// Bounded reason code of a service change (for example a
    /// `ConnectionLossReason` id), never free text. On an `entity_action`
    /// event, the failure message, bounded by the field limits.
    pub const REASON: &str = "reason";
    /// Part of the service a change concerns (for example a queue name).
    pub const COMPONENT: &str = "component";
    /// Unix milliseconds the condition began.
    pub const SINCE_MS: &str = "since_ms";
    /// Milliseconds the condition lasted.
    pub const DURATION_MS: &str = "duration_ms";
    /// The bounded values of [`SERVICE_STATUS`].
    pub const SERVICE_STATUSES: [&str; 9] = [
        "started",
        "stopping",
        "restarting",
        "paused",
        "resumed",
        "privilege_changed",
        "connection_lost",
        "degraded",
        "recovered",
    ];
    /// Display name of the app a network event is about.
    pub const APP_NAME: &str = "app_name";
    /// Display name of the package an install event is about.
    pub const PACKAGE_NAME: &str = "package_name";
    /// Display name of the device a device or hardware event is about.
    pub const DEVICE_NAME: &str = "device_name";
    /// Prefix of alert context entries (`detail.<key>`).
    pub const DETAIL_PREFIX: &str = "detail.";
    /// What an `entity_action` event did; one of [`ACTIONS`].
    pub const ACTION: &str = "action";
    /// The bounded values of [`ACTION`].
    pub const ACTIONS: [&str; 9] = [
        "end_process",
        "stop_service",
        "start_service",
        "restart_service",
        "delete",
        "force_delete",
        "find_lock_holders",
        "measure",
        "deleted_open_files",
    ];
    /// How an `entity_action` ended; one of [`OUTCOMES`].
    pub const OUTCOME: &str = "outcome";
    /// The bounded values of [`OUTCOME`].
    pub const OUTCOMES: [&str; 3] = ["succeeded", "failed", "cancelled"];
    /// The account an entity action ran for, resolved by the agent (the raw
    /// SID or uid when the lookup fails).
    pub const ACCOUNT: &str = "account";
    /// Items an entity action handled.
    pub const ITEMS: &str = "items";
    /// Bytes an entity action handled.
    pub const BYTES: &str = "bytes";
    /// How an entity action was approved; one of [`APPROVALS`].
    pub const APPROVAL: &str = "approval";
    /// The bounded values of [`APPROVAL`]: a UAC prompt answered for the
    /// installed helper, an app that was already elevated, polkit, or a
    /// LocalSystem or root caller.
    pub const APPROVALS: [&str; 4] = ["uac_prompt", "elevated_app", "polkit", "system"];
    /// The account the app declared it acted for, when it differs from
    /// [`ACCOUNT`]. Stated by the app and not verified.
    pub const REQUESTED_BY: &str = "requested_by";
}

/// The feature entity an event points at, so the UI can open it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SourceRef {
    /// `installs::PackageKey` of the package.
    InstallPackage {
        key: String,
    },
    /// App identity id of a network app.
    NetworkApp {
        app_identity_id: String,
    },
    ReachabilityTarget {
        target_id: String,
    },
    Alert {
        alert_id: i64,
    },
    Device {
        device_id: String,
    },
}

/// Per-kind switch and criticality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KindSetting {
    pub enabled: bool,
    pub criticality: Criticality,
}

impl KindSetting {
    pub const fn new(enabled: bool, criticality: Criticality) -> Self {
        Self {
            enabled,
            criticality,
        }
    }

    /// The shipped default for `kind`. Device added and removed and every
    /// hardware class are `Log` (saved, never unread); every other kind,
    /// including kinds this build does not know, is `Notify`.
    pub fn default_for(kind: &EventKind) -> Self {
        let criticality = match kind {
            EventKind::DeviceAdded
            | EventKind::DeviceRemoved
            | EventKind::HardwareChanged(_)
            | EventKind::AgentServiceChanged => Criticality::Log,
            EventKind::EntityAction => Criticality::Event,
            EventKind::NetworkFirstSeen
            | EventKind::NetworkServiceFirstSeen
            | EventKind::NetworkThroughput
            | EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed
            | EventKind::AgentUpdateAvailable
            | EventKind::AgentVersionChanged
            | EventKind::SystemFileChanged
            | EventKind::ReachabilityIncident
            | EventKind::Other(_) => Criticality::Notify,
        };
        Self::new(true, criticality)
    }

    /// The default `kind` had on the three-level scale (settings schema 1).
    fn three_level_default(kind: &EventKind) -> Criticality {
        match kind {
            EventKind::DeviceRemoved | EventKind::ReachabilityIncident => Criticality::Log,
            _ => Criticality::Event,
        }
    }

    /// Maps a setting saved on the three-level scale: a value equal to the
    /// old default takes the current default, `Event` (which then also
    /// notified) becomes `Notify`, and `Log` and `Alert` keep their meaning.
    fn from_three_level(kind: &EventKind, saved: KindSetting) -> Self {
        let criticality = if saved.criticality == Self::three_level_default(kind) {
            Self::default_for(kind).criticality
        } else if saved.criticality == Criticality::Event {
            Criticality::Notify
        } else {
            saved.criticality
        };
        Self::new(saved.enabled, criticality)
    }
}

/// [`EventSettings::schema_version`] written by this build.
pub const EVENT_SETTINGS_SCHEMA: u32 = 3;

/// Schema assumed when `schema_version` is missing: settings saved before
/// the marker existed used the three-level `Log`/`Event`/`Alert` scale.
const THREE_LEVEL_SCHEMA: u32 = 1;

/// First schema on the four-level `Log`/`Event`/`Notify`/`Alert` scale.
const FOUR_LEVEL_SCHEMA: u32 = 2;

/// First schema with a separate network service kind, which starts as a copy
/// of the saved network app setting.
const SERVICE_SPLIT_SCHEMA: u32 = 3;

/// Machine-wide event log settings.
///
/// Decoding upgrades older settings: a payload whose `schema_version` is
/// below [`EVENT_SETTINGS_SCHEMA`] (or missing) has its saved kind levels
/// mapped to the current scale and decodes as the current schema, so
/// settings in memory always use the current scale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredEventSettings")]
pub struct EventSettings {
    /// The criticality scale `kinds` is written in.
    pub schema_version: u32,
    pub kinds: BTreeMap<EventKind, KindSetting>,
    pub system_files: SystemFileWatch,
    pub network_throughput: ThroughputWatch,
    pub network_first_seen: NetworkFirstSeenOptions,
    /// Entities whose events of a kind are dropped instead of recorded, only for
    /// kinds where [`EventKind::supports_exclusions`] holds. Kinds without
    /// exclusions have no entry; edit through [`Self::with_exclusion`] and
    /// [`Self::without_exclusion`], which keep it that way.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exclusions: BTreeMap<EventKind, ExclusionList>,
}

impl Default for EventSettings {
    fn default() -> Self {
        Self {
            schema_version: EVENT_SETTINGS_SCHEMA,
            kinds: Self::default_kinds(),
            system_files: SystemFileWatch::default(),
            network_throughput: ThroughputWatch::default(),
            network_first_seen: NetworkFirstSeenOptions::default(),
            exclusions: BTreeMap::new(),
        }
    }
}

/// Decoding shape of [`EventSettings`]. Every field is optional; a missing
/// `kinds` map means every kind at its current default, while a saved map
/// may need upgrading.
#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredEventSettings {
    schema_version: Option<u32>,
    kinds: Option<BTreeMap<EventKind, KindSetting>>,
    system_files: SystemFileWatch,
    network_throughput: ThroughputWatch,
    network_first_seen: NetworkFirstSeenOptions,
    exclusions: BTreeMap<EventKind, ExclusionList>,
}

/// Kinds an earlier build defined and this one dropped. Their saved entries
/// are discarded at decode so they cannot resurface as `Other` settings.
fn is_removed_kind(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Other(id) if id == "alert_fired")
}

impl From<StoredEventSettings> for EventSettings {
    fn from(stored: StoredEventSettings) -> Self {
        let version = stored.schema_version.unwrap_or(THREE_LEVEL_SCHEMA);
        let kinds = match stored.kinds {
            None => Self::default_kinds(),
            Some(mut kinds) => {
                kinds.retain(|kind, _| !is_removed_kind(kind));
                if version < FOUR_LEVEL_SCHEMA {
                    kinds = kinds
                        .into_iter()
                        .map(|(kind, saved)| {
                            let setting = KindSetting::from_three_level(&kind, saved);
                            (kind, setting)
                        })
                        .collect();
                }
                if version < SERVICE_SPLIT_SCHEMA {
                    if let Some(app_setting) = kinds.get(&EventKind::NetworkFirstSeen).copied() {
                        kinds
                            .entry(EventKind::NetworkServiceFirstSeen)
                            .or_insert(app_setting);
                    }
                }
                kinds
            }
        };
        let mut exclusions = stored.exclusions;
        exclusions.retain(|_, list| !list.is_empty());
        Self {
            schema_version: version.max(EVENT_SETTINGS_SCHEMA),
            kinds,
            system_files: stored.system_files,
            network_throughput: stored.network_throughput,
            network_first_seen: stored.network_first_seen,
            exclusions,
        }
    }
}

impl EventSettings {
    fn default_kinds() -> BTreeMap<EventKind, KindSetting> {
        EventKind::known()
            .into_iter()
            .map(|kind| {
                let setting = KindSetting::default_for(&kind);
                (kind, setting)
            })
            .collect()
    }

    /// The setting for `kind`, or its default when it has no entry.
    pub fn effective(&self, kind: &EventKind) -> KindSetting {
        self.kinds
            .get(kind)
            .copied()
            .unwrap_or_else(|| KindSetting::default_for(kind))
    }

    /// The entities excluded from `kind`; empty when it has none.
    pub fn exclusions_for(&self, kind: &EventKind) -> &ExclusionList {
        static EMPTY: ExclusionList = ExclusionList(Vec::new());
        self.exclusions.get(kind).unwrap_or(&EMPTY)
    }

    /// Whether events of `kind` about the entity `key` are dropped.
    pub fn is_excluded(&self, kind: &EventKind, key: &str) -> bool {
        self.exclusions
            .get(kind)
            .is_some_and(|list| list.contains(key))
    }

    /// These settings with `entry` excluded from `kind`. Unchanged when the
    /// entity is already excluded or `kind` does not support exclusions.
    pub fn with_exclusion(&self, kind: &EventKind, entry: EntityExclusion) -> EventSettings {
        let mut settings = self.clone();
        if kind.supports_exclusions() {
            settings
                .exclusions
                .entry(kind.clone())
                .or_default()
                .add(entry);
        }
        settings
    }

    /// These settings without the exclusion of `key` from `kind`; a list left
    /// empty is removed.
    pub fn without_exclusion(&self, kind: &EventKind, key: &str) -> EventSettings {
        let mut settings = self.clone();
        if let Some(list) = settings.exclusions.get_mut(kind) {
            list.remove(key);
            if list.is_empty() {
                settings.exclusions.remove(kind);
            }
        }
        settings
    }

    /// Checks the user-supplied watch lists against this host's path style.
    pub fn validate(&self) -> Result<(), EventSettingsError> {
        self.validate_for(PathStyle::native())
    }

    /// [`Self::validate`] for an explicit path style.
    pub fn validate_for(&self, style: PathStyle) -> Result<(), EventSettingsError> {
        self.network_throughput.validate()?;
        self.validate_exclusions()?;
        let lists = [
            (WatchList::ExtraPaths, &self.system_files.extra_paths),
            (WatchList::IgnorePaths, &self.system_files.ignore_paths),
        ];
        for (list, entries) in lists {
            if entries.len() > MAX_WATCH_PATHS {
                return Err(EventSettingsError::TooManyEntries {
                    list,
                    count: entries.len(),
                });
            }
            for (index, entry) in entries.iter().enumerate() {
                if let Some(problem) = style.problem(entry) {
                    return Err(EventSettingsError::InvalidEntry {
                        list,
                        index,
                        problem,
                    });
                }
            }
        }
        Ok(())
    }

    fn validate_exclusions(&self) -> Result<(), EventSettingsError> {
        for (kind, list) in &self.exclusions {
            if list.is_empty() {
                continue;
            }
            if !kind.supports_exclusions() {
                return Err(EventSettingsError::ExclusionsNotSupported { kind: kind.clone() });
            }
            if list.len() > MAX_EXCLUSIONS {
                return Err(EventSettingsError::TooManyExclusions {
                    kind: kind.clone(),
                    count: list.len(),
                });
            }
            for (index, entry) in list.iter().enumerate() {
                let duplicate = list.0[..index]
                    .iter()
                    .any(|earlier| earlier.key == entry.key);
                let problem = if duplicate {
                    Some(ExclusionProblem::Duplicate)
                } else {
                    entry.problem()
                };
                if let Some(problem) = problem {
                    return Err(EventSettingsError::InvalidExclusion {
                        kind: kind.clone(),
                        index,
                        problem,
                    });
                }
            }
        }
        Ok(())
    }
}

/// Upper bound on entities in one kind's [`ExclusionList`].
pub const MAX_EXCLUSIONS: usize = 256;

/// Longest [`EntityExclusion::key`] in bytes.
pub const MAX_EXCLUSION_ID_BYTES: usize = 512;

/// Longest [`EntityExclusion::label`] in bytes.
pub const MAX_EXCLUSION_LABEL_BYTES: usize = 256;

/// One excluded entity. Matching is by `key` alone; `label` and `detail` are
/// what the user saw when adding it, kept for display. The serialized names
/// are those of the app-only exclusion this generalises.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityExclusion {
    /// The [`ExclusionKey::key`] of the entity (for an app, its
    /// [`crate::network::AppRef::app_identity_id`]). The shared
    /// unknown-process identity cannot be excluded.
    #[serde(rename = "app_identity_id")]
    pub key: String,
    pub label: String,
    #[serde(
        default,
        rename = "exe_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub detail: Option<String>,
}

impl EntityExclusion {
    pub fn new(
        key: impl Into<String>,
        label: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            detail,
        }
    }

    /// Why this entry may not be stored, if it may not. Duplicates are
    /// checked by the list.
    pub fn problem(&self) -> Option<ExclusionProblem> {
        let id = self.key.as_str();
        if id.is_empty() {
            Some(ExclusionProblem::EmptyId)
        } else if id.len() > MAX_EXCLUSION_ID_BYTES {
            Some(ExclusionProblem::IdTooLong)
        } else if id.chars().any(char::is_control) {
            Some(ExclusionProblem::IdContainsControl)
        } else if id == uplink_core::identity::UNKNOWN_PROCESS_ID {
            Some(ExclusionProblem::UnknownProcess)
        } else if self.label.len() > MAX_EXCLUSION_LABEL_BYTES {
            Some(ExclusionProblem::LabelTooLong)
        } else if self
            .detail
            .as_ref()
            .is_some_and(|path| path.len() > limits::MAX_PATH_BYTES)
        {
            Some(ExclusionProblem::PathTooLong)
        } else {
            None
        }
    }
}

/// The entities excluded from one event kind, in the order they were added,
/// at most one entry per key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExclusionList(Vec<EntityExclusion>);

impl ExclusionList {
    pub fn contains(&self, key: &str) -> bool {
        self.0.iter().any(|entry| entry.key == key)
    }

    /// Appends `entry` unless its entity is already listed; returns whether
    /// the list changed.
    pub fn add(&mut self, entry: EntityExclusion) -> bool {
        if self.contains(&entry.key) {
            return false;
        }
        self.0.push(entry);
        true
    }

    /// Removes the entry of `key`; returns whether the list changed.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|entry| entry.key != key);
        self.0.len() != before
    }

    pub fn get(&self, index: usize) -> Option<&EntityExclusion> {
        self.0.get(index)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, EntityExclusion> {
        self.0.iter()
    }
}

impl FromIterator<EntityExclusion> for ExclusionList {
    /// Keeps every entry, duplicates included, so validation sees exactly
    /// what was sent.
    fn from_iter<I: IntoIterator<Item = EntityExclusion>>(entries: I) -> Self {
        Self(entries.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a ExclusionList {
    type Item = &'a EntityExclusion;
    type IntoIter = std::slice::Iter<'a, EntityExclusion>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Why an [`EntityExclusion`] was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionProblem {
    EmptyId,
    IdTooLong,
    IdContainsControl,
    /// The shared identity of processes whose image could not be read.
    UnknownProcess,
    Duplicate,
    LabelTooLong,
    PathTooLong,
}

impl fmt::Display for ExclusionProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExclusionProblem::EmptyId => f.write_str("has no key"),
            ExclusionProblem::IdTooLong => {
                write!(f, "has a key longer than {MAX_EXCLUSION_ID_BYTES} bytes")
            }
            ExclusionProblem::IdContainsControl => {
                f.write_str("has a key with an invalid character")
            }
            ExclusionProblem::UnknownProcess => {
                f.write_str("is the shared unknown process, which cannot be excluded")
            }
            ExclusionProblem::Duplicate => f.write_str("lists an entity that is already excluded"),
            ExclusionProblem::LabelTooLong => {
                write!(
                    f,
                    "has a name longer than {MAX_EXCLUSION_LABEL_BYTES} bytes"
                )
            }
            ExclusionProblem::PathTooLong => write!(
                f,
                "has a program path longer than {} bytes",
                limits::MAX_PATH_BYTES
            ),
        }
    }
}

/// User-configurable system-file watch. Entries are absolute paths; whether
/// they exist is not checked. Ignore entries match by path-component prefix
/// or, when they contain `*` or `?`, as globs (still absolute).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemFileWatch {
    pub extra_paths: Vec<String>,
    pub ignore_paths: Vec<String>,
}

/// Options of the first-seen network kinds: whether a first connection by a
/// system process ([`crate::network::AppRef::system_process`]) is dropped
/// instead of recorded. Both default to on, also when settings saved before
/// the options existed are decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkFirstSeenOptions {
    /// Applies to [`EventKind::NetworkFirstSeen`].
    pub ignore_system_apps: bool,
    /// Applies to [`EventKind::NetworkServiceFirstSeen`].
    pub ignore_system_services: bool,
}

impl Default for NetworkFirstSeenOptions {
    fn default() -> Self {
        Self {
            ignore_system_apps: true,
            ignore_system_services: true,
        }
    }
}

impl NetworkFirstSeenOptions {
    /// Whether `kind` has an ignore-system-processes option.
    pub fn applies_to(kind: &EventKind) -> bool {
        matches!(
            kind,
            EventKind::NetworkFirstSeen | EventKind::NetworkServiceFirstSeen
        )
    }

    /// Whether system processes are ignored for `kind`; `false` for kinds
    /// without the option.
    pub fn ignores_system(&self, kind: &EventKind) -> bool {
        match kind {
            EventKind::NetworkFirstSeen => self.ignore_system_apps,
            EventKind::NetworkServiceFirstSeen => self.ignore_system_services,
            _ => false,
        }
    }

    /// Sets the option of `kind`; kinds without one are left alone.
    pub fn set_ignores_system(&mut self, kind: &EventKind, ignore: bool) {
        match kind {
            EventKind::NetworkFirstSeen => self.ignore_system_apps = ignore,
            EventKind::NetworkServiceFirstSeen => self.ignore_system_services = ignore,
            _ => {}
        }
    }
}

/// Per-app throughput thresholds above which a `NetworkThroughput` event
/// fires, one per direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredThroughputWatch", into = "StoredThroughputWatch")]
pub struct ThroughputWatch {
    /// Inbound plus outbound traffic of one app.
    pub combined: DirectionWatch,
    pub inbound: DirectionWatch,
    pub outbound: DirectionWatch,
}

/// Which traffic a [`DirectionWatch`] measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThroughputDirection {
    Combined,
    Inbound,
    Outbound,
}

/// One direction's switch and threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectionWatch {
    pub enabled: bool,
    /// Megabits per second (10^6 bits), bounds
    /// [`MIN_THROUGHPUT_MBPS`]..=[`MAX_THROUGHPUT_MBPS`]; refused, not clamped.
    pub threshold_mbps: u32,
}

pub const MIN_THROUGHPUT_MBPS: u32 = 1;
pub const MAX_THROUGHPUT_MBPS: u32 = 100_000;
pub const DEFAULT_THROUGHPUT_MBPS: u32 = 500;
pub const DEFAULT_COMBINED_THROUGHPUT_MBPS: u32 = 1000;

impl DirectionWatch {
    pub const fn new(enabled: bool, threshold_mbps: u32) -> Self {
        Self {
            enabled,
            threshold_mbps,
        }
    }

    /// The threshold in bytes per second, the unit of `AppTraffic`.
    pub const fn bytes_per_sec(&self) -> u64 {
        self.threshold_mbps as u64 * 125_000
    }
}

impl Default for DirectionWatch {
    fn default() -> Self {
        Self::new(true, DEFAULT_THROUGHPUT_MBPS)
    }
}

impl Default for ThroughputWatch {
    fn default() -> Self {
        Self {
            combined: DirectionWatch::new(true, DEFAULT_COMBINED_THROUGHPUT_MBPS),
            inbound: DirectionWatch::default(),
            outbound: DirectionWatch::default(),
        }
    }
}

/// Coding shape of [`ThroughputWatch`]. `threshold_mbps` is the single
/// threshold saved before directions existed; it is read as the combined
/// threshold, exactly as stored, when no `combined` entry is saved, and is
/// never written.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct StoredThroughputWatch {
    #[serde(skip_serializing)]
    threshold_mbps: Option<u32>,
    combined: Option<DirectionWatch>,
    inbound: DirectionWatch,
    outbound: DirectionWatch,
}

impl Default for StoredThroughputWatch {
    fn default() -> Self {
        let watch = ThroughputWatch::default();
        Self {
            threshold_mbps: None,
            combined: None,
            inbound: watch.inbound,
            outbound: watch.outbound,
        }
    }
}

impl From<StoredThroughputWatch> for ThroughputWatch {
    fn from(stored: StoredThroughputWatch) -> Self {
        let combined = match (stored.combined, stored.threshold_mbps) {
            (Some(combined), _) => combined,
            (None, Some(threshold_mbps)) => DirectionWatch::new(true, threshold_mbps),
            (None, None) => Self::default().combined,
        };
        Self {
            combined,
            inbound: stored.inbound,
            outbound: stored.outbound,
        }
    }
}

impl From<ThroughputWatch> for StoredThroughputWatch {
    fn from(watch: ThroughputWatch) -> Self {
        Self {
            threshold_mbps: None,
            combined: Some(watch.combined),
            inbound: watch.inbound,
            outbound: watch.outbound,
        }
    }
}

impl ThroughputWatch {
    pub const fn direction(&self, direction: ThroughputDirection) -> &DirectionWatch {
        match direction {
            ThroughputDirection::Combined => &self.combined,
            ThroughputDirection::Inbound => &self.inbound,
            ThroughputDirection::Outbound => &self.outbound,
        }
    }

    /// The `direction` threshold in bytes per second.
    pub const fn bytes_per_sec(&self, direction: ThroughputDirection) -> u64 {
        self.direction(direction).bytes_per_sec()
    }

    /// Checks the enabled directions only; a disabled one may hold any value.
    pub fn validate(&self) -> Result<(), EventSettingsError> {
        for watch in [&self.combined, &self.inbound, &self.outbound] {
            if watch.enabled
                && !(MIN_THROUGHPUT_MBPS..=MAX_THROUGHPUT_MBPS).contains(&watch.threshold_mbps)
            {
                return Err(EventSettingsError::ThroughputOutOfRange {
                    mbps: watch.threshold_mbps,
                });
            }
        }
        Ok(())
    }
}

/// Which path form [`EventSettings::validate_for`] accepts. The watcher runs
/// as LocalSystem/root and opens these paths with its own token, so only
/// local, plainly absolute paths are accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathStyle {
    /// Drive letter only (`C:\`, `C:/`). UNC (`\\server\share`,
    /// `\\server@80\x`, `//server`), device (`\\.\`), verbatim (`\\?\`) and
    /// NT (`\??\`) forms are refused: opening one would make the agent
    /// authenticate to a remote host or reach a raw device.
    Windows,
    /// Leading `/`, outside the `/proc`, `/sys` and `/dev` pseudo file
    /// systems.
    Unix,
}

/// Top-level Unix directories whose entries are kernel objects, not files.
const UNIX_PSEUDO_ROOTS: [&str; 3] = ["proc", "sys", "dev"];

impl PathStyle {
    pub const fn native() -> Self {
        if cfg!(windows) {
            PathStyle::Windows
        } else {
            PathStyle::Unix
        }
    }

    /// Whether `path` is absolute in this style: a drive-letter path on
    /// Windows, a leading `/` on Unix. Says nothing about the other rules in
    /// [`Self::problem`].
    pub fn is_absolute(self, path: &str) -> bool {
        match self {
            PathStyle::Unix => path.starts_with('/'),
            PathStyle::Windows => {
                let bytes = path.as_bytes();
                bytes.len() >= 3
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && Self::is_windows_separator(bytes[2])
            }
        }
    }

    /// Why `entry` may not be watched or ignored, if it may not. The same
    /// check the agent applies to `SetWatchPaths` and the watcher applies
    /// again before arming.
    pub fn problem(self, entry: &str) -> Option<PathProblem> {
        if entry.is_empty() {
            Some(PathProblem::Empty)
        } else if entry.chars().count() > MAX_WATCH_PATH_CHARS {
            Some(PathProblem::TooLong)
        } else if entry.contains('\0') {
            Some(PathProblem::ContainsNul)
        } else if self == PathStyle::Windows && Self::is_windows_remote_or_device(entry) {
            Some(PathProblem::NotLocal)
        } else if !self.is_absolute(entry) {
            Some(PathProblem::NotAbsolute)
        } else if self
            .components(entry)
            .any(|part| self.is_dot_component(part))
        {
            Some(PathProblem::DotComponent)
        } else if self == PathStyle::Unix
            && self
                .components(entry)
                .next()
                .is_some_and(|first| UNIX_PSEUDO_ROOTS.contains(&first))
        {
            Some(PathProblem::PseudoFileSystem)
        } else {
            None
        }
    }

    fn is_windows_separator(byte: u8) -> bool {
        byte == b'\\' || byte == b'/'
    }

    /// Two leading separators in any mix (`\\`, `//`, `\/`) start a UNC,
    /// device or verbatim path; `\??\` is the NT object namespace.
    fn is_windows_remote_or_device(entry: &str) -> bool {
        let bytes = entry.as_bytes();
        let double_separator = bytes.len() >= 2
            && Self::is_windows_separator(bytes[0])
            && Self::is_windows_separator(bytes[1]);
        let nt_namespace = bytes.len() >= 4
            && Self::is_windows_separator(bytes[0])
            && bytes[1] == b'?'
            && bytes[2] == b'?'
            && Self::is_windows_separator(bytes[3]);
        double_separator || nt_namespace
    }

    /// Non-empty path components after the root.
    fn components(self, entry: &str) -> impl Iterator<Item = &str> {
        let windows = self == PathStyle::Windows;
        entry
            .split(move |c: char| c == '/' || (windows && c == '\\'))
            .skip(usize::from(windows))
            .filter(|part| !part.is_empty())
    }

    /// `.` and `..`, plus on Windows any name of only dots and spaces, which
    /// Win32 path normalisation trims to one of them (`.. `, `...`).
    fn is_dot_component(self, part: &str) -> bool {
        match self {
            PathStyle::Unix => part == "." || part == "..",
            PathStyle::Windows => part.contains('.') && part.chars().all(|c| c == '.' || c == ' '),
        }
    }
}

/// One of the two [`SystemFileWatch`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchList {
    ExtraPaths,
    IgnorePaths,
}

impl fmt::Display for WatchList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WatchList::ExtraPaths => "system_files.extra_paths",
            WatchList::IgnorePaths => "system_files.ignore_paths",
        })
    }
}

/// Why a watch-list entry was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathProblem {
    Empty,
    TooLong,
    ContainsNul,
    NotAbsolute,
    /// A network share, device or namespace path rather than a local drive.
    NotLocal,
    /// Contains a `.` or `..` component.
    DotComponent,
    /// Under `/proc`, `/sys` or `/dev`.
    PseudoFileSystem,
}

impl fmt::Display for PathProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathProblem::Empty => f.write_str("is empty"),
            PathProblem::TooLong => write!(f, "is longer than {MAX_WATCH_PATH_CHARS} characters"),
            PathProblem::ContainsNul => f.write_str("contains an invalid character"),
            PathProblem::NotAbsolute => {
                f.write_str("is not a full path (start from the drive letter or /)")
            }
            PathProblem::NotLocal => f.write_str("is not on a local drive"),
            PathProblem::DotComponent => f.write_str("contains a . or .. folder"),
            PathProblem::PseudoFileSystem => f.write_str("is under /proc, /sys or /dev"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventSettingsError {
    #[error("{list} has {count} entries; at most {MAX_WATCH_PATHS} are allowed")]
    TooManyEntries { list: WatchList, count: usize },
    #[error("{list} entry {index} {problem}")]
    InvalidEntry {
        list: WatchList,
        index: usize,
        problem: PathProblem,
    },
    #[error(
        "throughput threshold {mbps} Mbps is outside {MIN_THROUGHPUT_MBPS}..={MAX_THROUGHPUT_MBPS}"
    )]
    ThroughputOutOfRange { mbps: u32 },
    #[error("{kind} does not support app exclusions")]
    ExclusionsNotSupported { kind: EventKind },
    #[error("{kind} has {count} app exclusions; at most {MAX_EXCLUSIONS} are allowed")]
    TooManyExclusions { kind: EventKind, count: usize },
    #[error("{kind} app exclusion {index} {problem}")]
    InvalidExclusion {
        kind: EventKind,
        index: usize,
        problem: ExclusionProblem,
    },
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

    fn record(id: i64, kind: EventKind) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: 1_700_000_000_000,
            kind,
            criticality: Criticality::Event,
            title: "Installed".into(),
            summary: "Test App 1.0".into(),
            details: Some("from msi".into()),
            source_ref: Some(SourceRef::InstallPackage {
                key: "msi:abc".into(),
            }),
            dedup_key: Some("install:msi:abc:1.0".into()),
            read: false,
            fields: vec![EventField::new(field::PUBLISHER, "Contoso")],
            path: Some("C:\\Program Files\\Test App".into()),
        }
    }

    #[test]
    fn detail_fields_and_path_round_trip_and_old_payloads_decode_with_defaults() {
        assert_round_trip(&record(1, EventKind::InstallAdded));

        let plain = EventRecord {
            fields: Vec::new(),
            path: None,
            ..record(2, EventKind::InstallAdded)
        };
        assert_round_trip(&plain);
        let bytes = rmp_serde::to_vec_named(&plain).expect("encode");
        assert!(
            !bytes.windows(6).any(|w| w == b"fields") && !bytes.windows(4).any(|w| w == b"path"),
            "empty detail fields are not written"
        );
        let back: EventRecord = rmp_serde::from_slice(&bytes).expect("decode without the new keys");
        assert!(back.fields.is_empty() && back.path.is_none());
    }

    fn every_kind() -> Vec<EventKind> {
        let mut kinds = EventKind::known();
        kinds.push(EventKind::Other("usb_storage_mounted".into()));
        kinds
    }

    #[test]
    fn every_kind_round_trips_through_messagepack_and_json() {
        for kind in every_kind() {
            assert_round_trip(&kind);
            let json = serde_json::to_string(&kind).expect("json encode");
            assert_eq!(json, format!("\"{}\"", kind.id()));
            let back: EventKind = serde_json::from_str(&json).expect("json decode");
            assert_eq!(back, kind);
        }
    }

    #[test]
    fn kind_ids_are_stable() {
        let expected = [
            (EventKind::NetworkFirstSeen, "network_first_seen"),
            (
                EventKind::NetworkServiceFirstSeen,
                "network_service_first_seen",
            ),
            (EventKind::NetworkThroughput, "network_throughput"),
            (EventKind::InstallAdded, "install_added"),
            (EventKind::InstallUpdated, "install_updated"),
            (EventKind::InstallRemoved, "install_removed"),
            (EventKind::InstallFailed, "install_failed"),
            (EventKind::AgentUpdateAvailable, "agent_update_available"),
            (EventKind::AgentVersionChanged, "agent_version_changed"),
            (EventKind::SystemFileChanged, "system_file_changed"),
            (EventKind::DeviceAdded, "device_added"),
            (EventKind::DeviceRemoved, "device_removed"),
            (
                EventKind::HardwareChanged(HardwareClass::Gpu),
                "hardware_changed.gpu",
            ),
            (
                EventKind::HardwareChanged(HardwareClass::Disk),
                "hardware_changed.disk",
            ),
            (
                EventKind::HardwareChanged(HardwareClass::Nic),
                "hardware_changed.nic",
            ),
            (
                EventKind::HardwareChanged(HardwareClass::Monitor),
                "hardware_changed.monitor",
            ),
            (
                EventKind::HardwareChanged(HardwareClass::Ram),
                "hardware_changed.ram",
            ),
            (EventKind::ReachabilityIncident, "reachability_incident"),
            (EventKind::AgentServiceChanged, "agent_service_changed"),
            (EventKind::EntityAction, "entity_action"),
            (EventKind::Other("custom".into()), "custom"),
        ];
        assert_eq!(expected.len(), every_kind().len());
        for (kind, id) in expected {
            assert_eq!(kind.id(), id);
            assert_eq!(EventKind::from_id(id), kind);
        }
        assert_eq!(
            EventKind::from_id("hardware_changed.fpga"),
            EventKind::Other("hardware_changed.fpga".into())
        );
        assert_eq!(
            EventKind::from_id(&EventKind::Other("device_added".into()).id()),
            EventKind::DeviceAdded
        );
    }

    #[test]
    fn missing_service_kind_defaults_to_log() {
        let kind = EventKind::from_id("agent_service_changed");
        assert_eq!(
            KindSetting::default_for(&kind),
            KindSetting::new(true, Criticality::Log)
        );
    }

    /// Settings saved before the kind existed carry no entry for it; the
    /// kind then follows its default, unread but without a notification.
    #[test]
    fn settings_without_the_entity_action_kind_default_to_event() {
        let mut older = EventSettings::default();
        older.kinds.remove(&EventKind::EntityAction);
        let bytes = rmp_serde::to_vec_named(&older).unwrap();
        let decoded: EventSettings = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(
            decoded.effective(&EventKind::EntityAction),
            KindSetting::new(true, Criticality::Event)
        );
        assert_eq!(
            EventKind::from_id("entity_action"),
            EventKind::EntityAction
        );
    }

    #[test]
    fn default_table_matches_the_documented_kinds() {
        let settings = EventSettings::default();
        assert_eq!(settings.schema_version, EVENT_SETTINGS_SCHEMA);
        assert_eq!(settings.kinds.len(), EventKind::known().len());
        assert!(!EventKind::known().iter().any(|k| k.id() == "alert_fired"));
        assert_eq!(EVENT_SETTINGS_SCHEMA, 3);
        for kind in EventKind::known() {
            let expected = if matches!(
                kind,
                EventKind::DeviceAdded
                    | EventKind::DeviceRemoved
                    | EventKind::HardwareChanged(_)
                    | EventKind::AgentServiceChanged
            ) {
                Criticality::Log
            } else if kind == EventKind::EntityAction {
                Criticality::Event
            } else {
                Criticality::Notify
            };
            assert_eq!(
                settings.kinds.get(&kind),
                Some(&KindSetting::new(true, expected)),
                "{kind}"
            );
        }
        assert_eq!(settings.system_files, SystemFileWatch::default());
    }

    #[test]
    fn throughput_watch_defaults_converts_and_validates() {
        let mut settings = EventSettings::default();
        let watch = settings.network_throughput;
        assert_eq!(watch.combined, DirectionWatch::new(true, 1000));
        assert_eq!(watch.inbound, DirectionWatch::new(true, 500));
        assert_eq!(watch.outbound, DirectionWatch::new(true, 500));
        assert_eq!(
            watch.bytes_per_sec(ThroughputDirection::Combined),
            125_000_000
        );
        assert_eq!(
            watch.bytes_per_sec(ThroughputDirection::Inbound),
            62_500_000
        );
        assert_eq!(
            watch.bytes_per_sec(ThroughputDirection::Outbound),
            62_500_000
        );
        for bad in [0, 100_001] {
            settings.network_throughput.outbound.threshold_mbps = bad;
            assert_eq!(
                settings.validate(),
                Err(EventSettingsError::ThroughputOutOfRange { mbps: bad })
            );
            settings.network_throughput.outbound.enabled = false;
            assert_eq!(settings.validate(), Ok(()), "disabled direction is ignored");
            settings.network_throughput.outbound.enabled = true;
        }
        for good in [1, 100_000] {
            settings.network_throughput.outbound.threshold_mbps = good;
            assert_eq!(settings.validate(), Ok(()));
        }
    }

    #[test]
    fn legacy_threshold_reads_as_the_combined_threshold() {
        let back: EventSettings =
            serde_json::from_str(r#"{"network_throughput":{"threshold_mbps":500}}"#)
                .expect("decode");
        assert_eq!(
            back.network_throughput.combined,
            DirectionWatch::new(true, 500)
        );
        assert_eq!(
            back.network_throughput.inbound,
            DirectionWatch::new(true, 500)
        );
        let json = serde_json::to_string(&back).expect("encode");
        assert!(json.contains("\"combined\""));
        let again: EventSettings = serde_json::from_str(&json).expect("decode");
        assert_eq!(again, back);
    }

    #[test]
    fn stale_alert_fired_entries_are_dropped_at_decode() {
        let v2 = r#"{"schema_version":2,"kinds":{"alert_fired":{"enabled":true,"criticality":"Event"},"device_added":{"enabled":true,"criticality":"Notify"}}}"#;
        let v1 = r#"{"kinds":{"alert_fired":{"enabled":true,"criticality":"Event"},"device_added":{"enabled":true,"criticality":"Event"}}}"#;
        for json in [v2, v1] {
            let settings: EventSettings = serde_json::from_str(json).expect("decode");
            assert_eq!(settings.kinds.len(), 1, "{json}");
            assert!(!settings
                .kinds
                .contains_key(&EventKind::Other("alert_fired".into())));
        }
    }

    #[test]
    fn current_schema_blob_keeps_its_stored_criticality() {
        let json = r#"{"schema_version":2,"kinds":{"reachability_incident":{"enabled":true,"criticality":"Event"},"device_added":{"enabled":true,"criticality":"Notify"}}}"#;
        let settings: EventSettings = serde_json::from_str(json).expect("decode");
        assert_eq!(
            settings.effective(&EventKind::ReachabilityIncident),
            KindSetting::new(true, Criticality::Event)
        );
        assert_eq!(
            settings.effective(&EventKind::DeviceAdded),
            KindSetting::new(true, Criticality::Notify)
        );
    }

    #[test]
    fn schema_two_settings_copy_the_app_setting_to_the_service_kind() {
        let json = r#"{"schema_version":2,"kinds":{"network_first_seen":{"enabled":false,"criticality":"Alert"}}}"#;
        let settings: EventSettings = serde_json::from_str(json).expect("decode");
        assert_eq!(settings.schema_version, 3);
        let expected = KindSetting::new(false, Criticality::Alert);
        assert_eq!(
            settings.kinds.get(&EventKind::NetworkFirstSeen),
            Some(&expected)
        );
        assert_eq!(
            settings.kinds.get(&EventKind::NetworkServiceFirstSeen),
            Some(&expected)
        );
        assert_eq!(settings.kinds.len(), 2);
    }

    #[test]
    fn schema_one_settings_upgrade_through_both_steps() {
        let json = r#"{"kinds":{"network_first_seen":{"enabled":false,"criticality":"Event"}}}"#;
        let settings: EventSettings = serde_json::from_str(json).expect("decode");
        assert_eq!(settings.schema_version, 3);
        let expected = KindSetting::new(false, Criticality::Notify);
        assert_eq!(
            settings.kinds.get(&EventKind::NetworkFirstSeen),
            Some(&expected)
        );
        assert_eq!(
            settings.kinds.get(&EventKind::NetworkServiceFirstSeen),
            Some(&expected)
        );
    }

    #[test]
    fn schema_three_settings_keep_their_own_service_entry() {
        let json = r#"{"schema_version":3,"kinds":{"network_first_seen":{"enabled":false,"criticality":"Alert"},"network_service_first_seen":{"enabled":true,"criticality":"Log"}}}"#;
        let settings: EventSettings = serde_json::from_str(json).expect("decode");
        assert_eq!(
            settings.kinds.get(&EventKind::NetworkServiceFirstSeen),
            Some(&KindSetting::new(true, Criticality::Log))
        );
        let only_app = r#"{"schema_version":3,"kinds":{"network_first_seen":{"enabled":false,"criticality":"Alert"}}}"#;
        let settings: EventSettings = serde_json::from_str(only_app).expect("decode");
        assert_eq!(settings.kinds.len(), 1);
        assert_eq!(
            settings.effective(&EventKind::NetworkServiceFirstSeen),
            KindSetting::default_for(&EventKind::NetworkServiceFirstSeen)
        );
    }

    #[test]
    fn ignoring_system_processes_is_on_by_default_and_per_kind() {
        let options = EventSettings::default().network_first_seen;
        assert!(options.ignore_system_apps && options.ignore_system_services);
        assert!(options.ignores_system(&EventKind::NetworkFirstSeen));
        assert!(options.ignores_system(&EventKind::NetworkServiceFirstSeen));
        assert!(!options.ignores_system(&EventKind::NetworkThroughput));
        assert!(!NetworkFirstSeenOptions::applies_to(
            &EventKind::NetworkThroughput
        ));

        let mut options = NetworkFirstSeenOptions::default();
        options.set_ignores_system(&EventKind::NetworkServiceFirstSeen, false);
        options.set_ignores_system(&EventKind::InstallAdded, false);
        assert!(options.ignores_system(&EventKind::NetworkFirstSeen));
        assert!(!options.ignores_system(&EventKind::NetworkServiceFirstSeen));
    }

    #[test]
    fn settings_saved_before_the_first_seen_options_decode_with_them_on() {
        let old = r#"{"schema_version":3,"kinds":{},"system_files":{},"network_throughput":{}}"#;
        let settings: EventSettings = serde_json::from_str(old).expect("json");
        assert_eq!(
            settings.network_first_seen,
            NetworkFirstSeenOptions::default()
        );
        let partial: EventSettings =
            serde_json::from_str(r#"{"network_first_seen":{"ignore_system_apps":false}}"#)
                .expect("partial");
        assert!(!partial.network_first_seen.ignore_system_apps);
        assert!(partial.network_first_seen.ignore_system_services);

        let mut changed = EventSettings::default();
        changed.network_first_seen.ignore_system_services = false;
        assert_round_trip(&changed);
        let json = serde_json::to_string(&changed).expect("json encode");
        let back: EventSettings = serde_json::from_str(&json).expect("json decode");
        assert_eq!(back, changed);
    }

    #[test]
    fn settings_saved_before_the_throughput_watch_decode_with_its_default() {
        let back: EventSettings = serde_json::from_str(r#"{"system_files":{}}"#).expect("decode");
        assert_eq!(back.network_throughput, ThroughputWatch::default());
    }

    #[test]
    fn effective_falls_back_to_the_default_for_a_missing_key() {
        let mut settings = EventSettings::default();
        settings.kinds.clear();
        settings.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(false, Criticality::Alert),
        );

        assert_eq!(
            settings.effective(&EventKind::InstallAdded),
            KindSetting::new(false, Criticality::Alert)
        );
        assert_eq!(
            settings.effective(&EventKind::DeviceRemoved),
            KindSetting::new(true, Criticality::Log)
        );
        assert_eq!(
            settings.effective(&EventKind::Other("from_the_future".into())),
            KindSetting::new(true, Criticality::Notify)
        );
    }

    #[test]
    fn settings_decode_missing_fields_as_defaults() {
        let settings: EventSettings = serde_json::from_str("{}").expect("empty object");
        assert_eq!(settings, EventSettings::default());
        let settings: EventSettings = serde_json::from_str(
            r#"{"kinds":{"device_added":{"enabled":false,"criticality":"Log"}}}"#,
        )
        .expect("kinds only");
        assert_eq!(
            settings.effective(&EventKind::DeviceAdded),
            KindSetting::new(false, Criticality::Log)
        );
        assert_eq!(settings.system_files, SystemFileWatch::default());
    }

    /// The settings shape saved before `Notify` existed, encoded the way the
    /// settings table holds it.
    #[derive(Serialize)]
    struct ThreeLevelSettings {
        kinds: BTreeMap<EventKind, KindSetting>,
        system_files: SystemFileWatch,
        network_throughput: LegacyThroughput,
    }

    #[derive(Serialize)]
    struct LegacyThroughput {
        threshold_mbps: u32,
    }

    #[test]
    fn three_level_settings_upgrade_to_the_current_scale() {
        let mut kinds = BTreeMap::new();
        let saved = [
            // Old default `Event` (which notified) takes the new default.
            (
                EventKind::InstallAdded,
                true,
                Criticality::Event,
                Criticality::Notify,
            ),
            // Old default `Log` takes the new default, whatever it is.
            (
                EventKind::DeviceRemoved,
                true,
                Criticality::Log,
                Criticality::Log,
            ),
            // Old default `Event` on a device kind takes the new default `Log`.
            (
                EventKind::DeviceAdded,
                true,
                Criticality::Event,
                Criticality::Log,
            ),
            (
                EventKind::ReachabilityIncident,
                true,
                Criticality::Log,
                Criticality::Notify,
            ),
            // A raised `Event` still notifies.
            (
                EventKind::ReachabilityIncident,
                true,
                Criticality::Event,
                Criticality::Notify,
            ),
            // `Log` below the old default and `Alert` keep their meaning.
            (
                EventKind::SystemFileChanged,
                true,
                Criticality::Log,
                Criticality::Log,
            ),
            (
                EventKind::DeviceAdded,
                true,
                Criticality::Alert,
                Criticality::Alert,
            ),
            (
                EventKind::Other("future".into()),
                false,
                Criticality::Event,
                Criticality::Notify,
            ),
        ];
        for (kind, enabled, old, new) in saved {
            kinds.insert(kind.clone(), KindSetting::new(enabled, old));
            let legacy = ThreeLevelSettings {
                kinds: kinds.clone(),
                system_files: SystemFileWatch {
                    extra_paths: vec!["/etc/hosts".into()],
                    ignore_paths: Vec::new(),
                },
                network_throughput: LegacyThroughput { threshold_mbps: 42 },
            };
            let bytes = rmp_serde::to_vec_named(&legacy).expect("encode");
            let upgraded: EventSettings = rmp_serde::from_slice(&bytes).expect("decode");
            assert_eq!(upgraded.schema_version, EVENT_SETTINGS_SCHEMA);
            assert_eq!(
                upgraded.kinds.get(&kind),
                Some(&KindSetting::new(enabled, new)),
                "{kind} saved as {old:?}"
            );
            assert_eq!(upgraded.kinds.len(), kinds.len(), "no entries are added");
            assert_eq!(upgraded.system_files, legacy.system_files);
            assert_eq!(upgraded.network_throughput.combined.threshold_mbps, 42);

            // Re-encoding writes the marker, so a second load is a no-op.
            let again: EventSettings =
                rmp_serde::from_slice(&rmp_serde::to_vec_named(&upgraded).expect("encode"))
                    .expect("decode");
            assert_eq!(again, upgraded);
        }

        let json = r#"{"kinds":{"install_added":{"enabled":true,"criticality":"Event"}}}"#;
        let upgraded: EventSettings = serde_json::from_str(json).expect("json");
        assert_eq!(
            upgraded.effective(&EventKind::InstallAdded),
            KindSetting::new(true, Criticality::Notify)
        );
    }

    #[test]
    fn current_schema_settings_decode_unchanged() {
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(true, Criticality::Event),
        );
        settings.kinds.insert(
            EventKind::DeviceRemoved,
            KindSetting::new(true, Criticality::Log),
        );
        assert_round_trip(&settings);
        let json = serde_json::to_string(&settings).expect("json encode");
        assert!(json.contains("\"schema_version\":3"));
        let back: EventSettings = serde_json::from_str(&json).expect("json decode");
        assert_eq!(back, settings);
    }

    #[test]
    fn settings_round_trip_through_messagepack_and_json() {
        let mut settings = EventSettings::default();
        settings.kinds.insert(
            EventKind::HardwareChanged(HardwareClass::Monitor),
            KindSetting::new(false, Criticality::Alert),
        );
        settings.kinds.insert(
            EventKind::Other("x".into()),
            KindSetting::new(true, Criticality::Log),
        );
        settings.system_files.extra_paths.push("/etc/hosts".into());
        settings.system_files.ignore_paths.push("/etc/*.bak".into());
        assert_round_trip(&settings);
        let json = serde_json::to_string(&settings).expect("json encode");
        assert!(json.contains("\"hardware_changed.monitor\":"));
        let back: EventSettings = serde_json::from_str(&json).expect("json decode");
        assert_eq!(back, settings);
    }

    #[test]
    fn validate_accepts_absolute_paths_and_globs() {
        let mut settings = EventSettings::default();
        settings.system_files.extra_paths = vec![r"C:\Windows\System32\drivers\etc\hosts".into()];
        settings.system_files.ignore_paths = vec![
            r"D:\share\*.tmp".into(),
            "C:/Temp/?.log".into(),
            r"C:\Data\v1.2\...name".into(),
        ];
        assert_eq!(settings.validate_for(PathStyle::Windows), Ok(()));

        settings.system_files.extra_paths = vec!["/etc/hosts".into(), "/var/.cache".into()];
        settings.system_files.ignore_paths = vec![
            "/etc/*.bak".into(),
            "/var/cache".into(),
            "/home/u/...".into(),
            "/process".into(),
            "/srv/proc".into(),
        ];
        assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()));
        assert_eq!(EventSettings::default().validate(), Ok(()));
    }

    #[test]
    fn validate_rejects_each_path_rule() {
        let cases = [
            (PathStyle::Unix, String::new(), PathProblem::Empty),
            (
                PathStyle::Unix,
                format!("/{}", "a".repeat(MAX_WATCH_PATH_CHARS)),
                PathProblem::TooLong,
            ),
            (
                PathStyle::Unix,
                "/etc/\0hosts".into(),
                PathProblem::ContainsNul,
            ),
            (
                PathStyle::Unix,
                "etc/hosts".into(),
                PathProblem::NotAbsolute,
            ),
            (PathStyle::Unix, "*.bak".into(), PathProblem::NotAbsolute),
            (
                PathStyle::Unix,
                r"C:\Windows".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                "/etc/hosts".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                r"C:Windows".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                r"Windows\System32".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                r"\Windows".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                r"\\\share".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\\server\share".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\\server@80\x".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\\server@SSL@443\DavWWWRoot\x".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                "//server/share".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\/server\share".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\\?\C:\Windows".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\\?\UNC\server\share".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\\.\PhysicalDrive0".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                "//./pipe/x".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\??\C:\Windows".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"\??\UNC\server\share".into(),
                PathProblem::NotLocal,
            ),
            (
                PathStyle::Windows,
                r"Global\??\C:\x".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                r"1:\Windows".into(),
                PathProblem::NotAbsolute,
            ),
            (
                PathStyle::Windows,
                r"C:\Windows\..\Users".into(),
                PathProblem::DotComponent,
            ),
            (
                PathStyle::Windows,
                r"C:\Windows\.\System32".into(),
                PathProblem::DotComponent,
            ),
            (
                PathStyle::Windows,
                "C:/Windows/.. /Users".into(),
                PathProblem::DotComponent,
            ),
            (
                PathStyle::Windows,
                r"C:\Windows\...".into(),
                PathProblem::DotComponent,
            ),
            (
                PathStyle::Unix,
                "/proc".into(),
                PathProblem::PseudoFileSystem,
            ),
            (
                PathStyle::Unix,
                "/proc/1/environ".into(),
                PathProblem::PseudoFileSystem,
            ),
            (
                PathStyle::Unix,
                "//sys/kernel".into(),
                PathProblem::PseudoFileSystem,
            ),
            (
                PathStyle::Unix,
                "/dev/sda".into(),
                PathProblem::PseudoFileSystem,
            ),
            (
                PathStyle::Unix,
                "/etc/../proc/1".into(),
                PathProblem::DotComponent,
            ),
            (
                PathStyle::Unix,
                "/etc/./hosts".into(),
                PathProblem::DotComponent,
            ),
            (PathStyle::Unix, "/..".into(), PathProblem::DotComponent),
            (PathStyle::Unix, "./etc".into(), PathProblem::NotAbsolute),
        ];
        for (style, entry, problem) in cases {
            for list in [WatchList::ExtraPaths, WatchList::IgnorePaths] {
                let mut settings = EventSettings::default();
                let target = match list {
                    WatchList::ExtraPaths => &mut settings.system_files.extra_paths,
                    WatchList::IgnorePaths => &mut settings.system_files.ignore_paths,
                };
                *target = vec![if style == PathStyle::Unix {
                    "/ok".into()
                } else {
                    r"C:\ok".into()
                }];
                target.push(entry.clone());
                assert_eq!(
                    settings.validate_for(style),
                    Err(EventSettingsError::InvalidEntry {
                        list,
                        index: 1,
                        problem
                    }),
                    "{style:?} {entry:?}"
                );
            }
        }
        let exactly_max = format!("/{}", "a".repeat(MAX_WATCH_PATH_CHARS - 1));
        let mut settings = EventSettings::default();
        settings.system_files.extra_paths = vec![exactly_max];
        assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()));
    }

    #[test]
    fn validate_enforces_the_entry_count_limit() {
        let mut settings = EventSettings::default();
        settings.system_files.ignore_paths = vec!["/tmp".to_string(); MAX_WATCH_PATHS];
        assert_eq!(settings.validate_for(PathStyle::Unix), Ok(()));
        settings.system_files.ignore_paths.push("/tmp".into());
        assert_eq!(
            settings.validate_for(PathStyle::Unix),
            Err(EventSettingsError::TooManyEntries {
                list: WatchList::IgnorePaths,
                count: MAX_WATCH_PATHS + 1
            })
        );
        let mut settings = EventSettings::default();
        settings.system_files.extra_paths = vec!["/tmp".to_string(); MAX_WATCH_PATHS + 1];
        assert!(matches!(
            settings.validate_for(PathStyle::Unix),
            Err(EventSettingsError::TooManyEntries {
                list: WatchList::ExtraPaths,
                ..
            })
        ));
    }

    fn excluded(id: &str) -> EntityExclusion {
        EntityExclusion::new(id, format!("{id}.exe"), Some(format!(r"C:\Apps\{id}.exe")))
    }

    #[test]
    fn an_exclusion_list_dedupes_by_app_and_removes_by_app() {
        let mut list = ExclusionList::default();
        assert!(list.add(excluded("app-1")));
        assert!(list.add(EntityExclusion::new("app-2", "Two", None)));
        assert!(!list.add(EntityExclusion::new("app-1", "Renamed", None)));
        assert_eq!(list.len(), 2);
        assert_eq!(list.get(0).map(|e| e.label.as_str()), Some("app-1.exe"));
        assert!(list.contains("app-2") && !list.contains("app-3"));
        assert!(list.remove("app-1"));
        assert!(!list.remove("app-1"));
        assert_eq!(
            list.iter()
                .map(|e| e.key.as_str())
                .collect::<Vec<_>>(),
            ["app-2"]
        );
    }

    #[test]
    fn with_and_without_exclusion_are_idempotent_and_leave_no_empty_list() {
        let kind = EventKind::NetworkThroughput;
        let base = EventSettings::default();
        let once = base.with_exclusion(&kind, excluded("app-1"));
        assert_eq!(once.with_exclusion(&kind, excluded("app-1")), once);
        assert!(once.is_excluded(&kind, "app-1"));
        assert!(!once.is_excluded(&kind, "app-2"));
        assert!(!once.is_excluded(&EventKind::NetworkFirstSeen, "app-1"));
        assert_eq!(once.exclusions_for(&kind).len(), 1);

        let removed = once.without_exclusion(&kind, "app-1");
        assert_eq!(removed, base);
        assert!(removed.exclusions.is_empty());
        assert_eq!(removed.without_exclusion(&kind, "app-1"), base);
        assert!(removed.exclusions_for(&kind).is_empty());

        assert_eq!(
            base.with_exclusion(&EventKind::SystemFileChanged, excluded("app-1")),
            base,
            "a kind without exclusions is left alone"
        );
    }

    #[test]
    fn every_kind_maps_to_its_exclusion_subject() {
        use ExclusionSubject::*;
        for kind in every_kind() {
            let expected = match &kind {
                EventKind::NetworkFirstSeen | EventKind::NetworkThroughput => Some(App),
                EventKind::NetworkServiceFirstSeen => Some(Service),
                EventKind::InstallAdded
                | EventKind::InstallUpdated
                | EventKind::InstallRemoved
                | EventKind::InstallFailed => Some(Package),
                EventKind::DeviceAdded
                | EventKind::DeviceRemoved
                | EventKind::HardwareChanged(_) => Some(Device),
                EventKind::ReachabilityIncident => Some(Target),
                EventKind::AgentServiceChanged => Some(Component),
                _ => None,
            };
            assert_eq!(kind.exclusion_subject(), expected, "{kind}");
            assert_eq!(kind.supports_exclusions(), expected.is_some(), "{kind}");
        }
        assert_eq!(EventKind::SystemFileChanged.exclusion_subject(), None);
        assert_eq!(ExclusionSubject::Package.noun(), "package");
    }

    fn keyed(
        kind: EventKind,
        source_ref: Option<SourceRef>,
        fields: &[(&str, &str)],
    ) -> Option<ExclusionKey> {
        let fields: Vec<_> = fields.iter().map(|(k, v)| EventField::new(*k, *v)).collect();
        let from_draft = ExclusionKey::of(&kind, source_ref.as_ref(), &fields);
        let mut stored = record(1, kind);
        stored.source_ref = source_ref;
        stored.fields = fields;
        assert_eq!(
            ExclusionKey::of(&stored.kind, stored.source_ref.as_ref(), &stored.fields),
            from_draft
        );
        from_draft
    }

    #[test]
    fn exclusion_keys_come_from_each_kinds_entity() {
        let app = SourceRef::NetworkApp {
            app_identity_id: "app-1".into(),
        };
        let key = keyed(
            EventKind::NetworkThroughput,
            Some(app.clone()),
            &[(field::EXE_PATH, "/usr/bin/curl")],
        )
        .unwrap();
        assert_eq!(
            (key.key.as_str(), key.label.as_str(), key.detail.as_deref()),
            ("app-1", "curl", Some("/usr/bin/curl"))
        );
        let key = keyed(
            EventKind::NetworkFirstSeen,
            Some(app.clone()),
            &[(field::APP_NAME, "Curl")],
        )
        .unwrap();
        assert_eq!((key.key.as_str(), key.label.as_str()), ("app-1", "Curl"));
        assert!(keyed(EventKind::NetworkServiceFirstSeen, Some(app), &[]).is_some());

        let package = SourceRef::InstallPackage { key: "pkg".into() };
        let key = keyed(
            EventKind::InstallAdded,
            Some(package),
            &[(field::PACKAGE_NAME, "Pkg")],
        )
        .unwrap();
        assert_eq!((key.key.as_str(), key.label.as_str()), ("pkg", "Pkg"));

        let device = SourceRef::Device {
            device_id: "dev".into(),
        };
        let key = keyed(
            EventKind::HardwareChanged(HardwareClass::Gpu),
            Some(device),
            &[(field::DEVICE_NAME, "Card")],
        )
        .unwrap();
        assert_eq!((key.key.as_str(), key.label.as_str()), ("dev", "Card"));

        let target = SourceRef::ReachabilityTarget {
            target_id: "t1".into(),
        };
        let key = keyed(
            EventKind::ReachabilityIncident,
            Some(target),
            &[(field::TARGET, "example.com")],
        )
        .unwrap();
        assert_eq!((key.key.as_str(), key.label.as_str()), ("t1", "example.com"));
    }

    #[test]
    fn service_changes_key_only_on_health_events_with_a_component() {
        let health = [(field::SERVICE_STATUS, "degraded"), (field::COMPONENT, "queue")];
        let key = keyed(EventKind::AgentServiceChanged, None, &health).unwrap();
        assert_eq!(key.key, "queue");
        let recovered = [(field::SERVICE_STATUS, "recovered"), (field::COMPONENT, "queue")];
        assert!(keyed(EventKind::AgentServiceChanged, None, &recovered).is_some());
        let lifecycle = [(field::SERVICE_STATUS, "started")];
        assert_eq!(keyed(EventKind::AgentServiceChanged, None, &lifecycle), None);
        let wrong = [(field::SERVICE_STATUS, "started"), (field::COMPONENT, "queue")];
        assert_eq!(keyed(EventKind::AgentServiceChanged, None, &wrong), None);
    }

    #[test]
    fn kinds_without_an_entity_have_no_key() {
        let app = SourceRef::NetworkApp {
            app_identity_id: "app-1".into(),
        };
        assert_eq!(keyed(EventKind::SystemFileChanged, Some(app.clone()), &[]), None);
        assert_eq!(keyed(EventKind::AgentVersionChanged, Some(app), &[]), None);
        assert_eq!(keyed(EventKind::NetworkThroughput, None, &[]), None);
    }

    #[test]
    fn old_exclusion_json_decodes_and_round_trips_with_the_same_names() {
        let old = r#"{"app_identity_id":"x","label":"y","exe_path":"p"}"#;
        let entry: EntityExclusion = serde_json::from_str(old).unwrap();
        assert_eq!(entry, EntityExclusion::new("x", "y", Some("p".into())));
        assert_eq!(serde_json::to_string(&entry).unwrap(), old);
    }

    #[test]
    fn long_package_keys_validate_and_control_characters_do_not() {
        let kind = EventKind::InstallAdded;
        let with = |key: String| {
            let mut settings = EventSettings::default();
            settings
                .exclusions
                .insert(kind.clone(), [EntityExclusion::new(key, "p", None)].into_iter().collect());
            settings.validate_for(PathStyle::Unix)
        };
        assert_eq!(with("k".repeat(300)), Ok(()));
        assert!(with("k\u{7}".into()).is_err());
    }

    #[test]
    fn exclusions_round_trip_and_older_settings_decode_without_any() {
        let settings = EventSettings::default()
            .with_exclusion(&EventKind::NetworkThroughput, excluded("app-1"))
            .with_exclusion(
                &EventKind::NetworkThroughput,
                EntityExclusion::new("app-2", "Two", None),
            );
        assert_round_trip(&settings);
        let json = serde_json::to_string(&settings).expect("json encode");
        assert!(json.contains(r#""exclusions":{"network_throughput":[{"app_identity_id":"app-1""#));
        let back: EventSettings = serde_json::from_str(&json).expect("json decode");
        assert_eq!(back, settings);

        let default_json = serde_json::to_string(&EventSettings::default()).expect("encode");
        assert!(
            !default_json.contains("exclusions"),
            "no exclusions are not written"
        );

        for old in [
            r#"{"kinds":{"install_added":{"enabled":true,"criticality":"Event"}}}"#,
            r#"{"schema_version":2,"kinds":{}}"#,
            r#"{"schema_version":3,"kinds":{},"system_files":{},"network_throughput":{}}"#,
        ] {
            let decoded: EventSettings = serde_json::from_str(old).expect("decode");
            assert!(decoded.exclusions.is_empty(), "{old}");
            assert_eq!(decoded.schema_version, 3);
        }
        let emptied: EventSettings =
            serde_json::from_str(r#"{"exclusions":{"network_throughput":[]}}"#).expect("decode");
        assert!(emptied.exclusions.is_empty(), "empty lists are dropped");
    }

    #[test]
    fn validate_refuses_bad_exclusions() {
        let kind = EventKind::NetworkThroughput;
        let with = |kind: EventKind, entries: Vec<EntityExclusion>| {
            let mut settings = EventSettings::default();
            settings
                .exclusions
                .insert(kind, entries.into_iter().collect());
            settings.validate()
        };
        assert_eq!(with(kind.clone(), vec![excluded("app-1")]), Ok(()));
        assert_eq!(with(EventKind::SystemFileChanged, Vec::new()), Ok(()));

        for unsupported in [
            EventKind::SystemFileChanged,
            EventKind::AgentVersionChanged,
            EventKind::Other("future".into()),
        ] {
            assert_eq!(
                with(unsupported.clone(), vec![excluded("app-1")]),
                Err(EventSettingsError::ExclusionsNotSupported { kind: unsupported })
            );
        }

        let many: Vec<_> = (0..=MAX_EXCLUSIONS)
            .map(|i| excluded(&format!("app-{i}")))
            .collect();
        assert_eq!(with(kind.clone(), many[..MAX_EXCLUSIONS].to_vec()), Ok(()));
        assert_eq!(
            with(kind.clone(), many),
            Err(EventSettingsError::TooManyExclusions {
                kind: kind.clone(),
                count: MAX_EXCLUSIONS + 1
            })
        );

        let cases = [
            (EntityExclusion::new("", "x", None), ExclusionProblem::EmptyId),
            (
                EntityExclusion::new("a".repeat(MAX_EXCLUSION_ID_BYTES + 1), "x", None),
                ExclusionProblem::IdTooLong,
            ),
            (
                EntityExclusion::new("app-\n1", "x", None),
                ExclusionProblem::IdContainsControl,
            ),
            (
                EntityExclusion::new(uplink_core::identity::UNKNOWN_PROCESS_ID, "Unknown", None),
                ExclusionProblem::UnknownProcess,
            ),
            (
                EntityExclusion::new("app-9", "n".repeat(MAX_EXCLUSION_LABEL_BYTES + 1), None),
                ExclusionProblem::LabelTooLong,
            ),
            (
                EntityExclusion::new("app-9", "x", Some("p".repeat(limits::MAX_PATH_BYTES + 1))),
                ExclusionProblem::PathTooLong,
            ),
            (excluded("app-0"), ExclusionProblem::Duplicate),
        ];
        for (entry, problem) in cases {
            assert_eq!(
                with(kind.clone(), vec![excluded("app-0"), entry.clone()]),
                Err(EventSettingsError::InvalidExclusion {
                    kind: kind.clone(),
                    index: 1,
                    problem
                }),
                "{entry:?}"
            );
        }
        let at_limits = EntityExclusion::new(
            "a".repeat(MAX_EXCLUSION_ID_BYTES),
            "n".repeat(MAX_EXCLUSION_LABEL_BYTES),
            Some("p".repeat(limits::MAX_PATH_BYTES)),
        );
        assert_eq!(with(kind, vec![at_limits]), Ok(()));
    }

    /// The UI sends the newest id it has shown; an event appended after the
    /// click has a larger id and so stays unread.
    #[test]
    fn mark_all_read_covers_only_ids_up_to_the_clicked_watermark() {
        let click = ConfigureCommand::MarkAllRead { up_to_id: 10 };
        assert!(click.marks_read(&record(9, EventKind::InstallAdded)));
        assert!(click.marks_read(&record(10, EventKind::InstallAdded)));
        assert!(!click.marks_read(&record(11, EventKind::InstallAdded)));

        let single = ConfigureCommand::MarkRead { ids: vec![3, 7] };
        assert!(single.marks_read(&record(7, EventKind::DeviceAdded)));
        assert!(!single.marks_read(&record(8, EventKind::DeviceAdded)));
        assert!(!ConfigureCommand::SetSettings(EventSettings::default())
            .marks_read(&record(1, EventKind::DeviceAdded)));
        assert!(!ConfigureCommand::SetWatchPaths(WatchGuard::default())
            .marks_read(&record(1, EventKind::DeviceAdded)));
        assert!(!ConfigureCommand::MarkUnread { ids: vec![7] }
            .marks_read(&record(7, EventKind::DeviceAdded)));
    }

    fn full_guard() -> WatchGuard {
        WatchGuard {
            system_files: Some(SystemFileWatch {
                extra_paths: vec!["/etc/hosts".into()],
                ignore_paths: vec!["/etc/*.bak".into()],
            }),
            system_file_changed: Some(KindSetting::new(false, Criticality::Log)),
        }
    }

    #[test]
    fn set_watch_paths_round_trips_and_absent_fields_decode_as_none() {
        for guard in [WatchGuard::default(), full_guard()] {
            assert_round_trip(&Command::Configure(ConfigureCommand::SetWatchPaths(guard)));
        }
        let guard: WatchGuard = serde_json::from_str("{}").expect("empty object");
        assert_eq!(guard, WatchGuard::default());
        let guard: WatchGuard = serde_json::from_str(
            r#"{"system_file_changed":{"enabled":true,"criticality":"Alert"}}"#,
        )
        .expect("kind only");
        assert_eq!(guard.system_files, None);
        assert_eq!(
            guard.system_file_changed,
            Some(KindSetting::new(true, Criticality::Alert))
        );
    }

    #[test]
    fn a_watch_guard_replaces_only_its_own_fields() {
        let mut current = EventSettings::default();
        current.system_files.extra_paths.push("/srv".into());
        current.kinds.insert(
            EventKind::InstallAdded,
            KindSetting::new(false, Criticality::Log),
        );
        current.network_throughput.combined.threshold_mbps = 42;
        assert_eq!(WatchGuard::default().applied_to(&current), current);

        let applied = full_guard().applied_to(&current);
        assert_eq!(applied.system_files, full_guard().system_files.unwrap());
        assert_eq!(
            applied.effective(&EventKind::SystemFileChanged),
            KindSetting::new(false, Criticality::Log)
        );
        assert_eq!(
            applied.effective(&EventKind::InstallAdded),
            KindSetting::new(false, Criticality::Log)
        );
        assert_eq!(applied.network_throughput, current.network_throughput);
    }

    #[test]
    fn criticality_orders_and_tracks_read_state() {
        assert!(Criticality::Log < Criticality::Event);
        assert!(Criticality::Event < Criticality::Notify);
        assert!(Criticality::Notify < Criticality::Alert);
        assert!(Criticality::ALL.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!Criticality::Log.tracks_read_state());
        assert!(Criticality::Event.tracks_read_state());
        assert!(Criticality::Notify.tracks_read_state());
        assert!(Criticality::Alert.tracks_read_state());
    }

    #[test]
    fn criticality_is_encoded_by_name() {
        for level in Criticality::ALL {
            assert_round_trip(&level);
            let json = serde_json::to_string(&level).expect("json");
            assert_eq!(json, format!("\"{level:?}\""));
        }
        let bytes = rmp_serde::to_vec_named(&Criticality::Notify).expect("encode");
        assert!(bytes.windows(6).any(|w| w == b"Notify"));
    }

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let read = Request::from_command(&Command::Read(ReadCommand::UnreadCount)).unwrap();
        assert_eq!(read.tier, PermissionTier::Read);
        assert_eq!(read.pillar, PILLAR);
        let configure = Request::from_command(&Command::Configure(ConfigureCommand::MarkAllRead {
            up_to_id: 1,
        }))
        .unwrap();
        assert_eq!(configure.tier, PermissionTier::Configure);
    }

    #[test]
    fn messages_round_trip() {
        let mut query = EventListQuery::new(TimeRange::new(0, 10), 50);
        query.kinds = vec![
            EventKind::HardwareChanged(HardwareClass::Ram),
            EventKind::Other("x".into()),
        ];
        query.min_criticality = Some(Criticality::Notify);
        query.unread_only = true;
        query.before_id = Some(99);
        for command in [
            Command::Read(ReadCommand::List(query)),
            Command::Read(ReadCommand::UnreadCount),
            Command::Read(ReadCommand::Settings),
            Command::Configure(ConfigureCommand::MarkRead { ids: vec![1, 2] }),
            Command::Configure(ConfigureCommand::MarkAllRead { up_to_id: 42 }),
            Command::Configure(ConfigureCommand::SetSettings(EventSettings::default())),
            Command::Configure(ConfigureCommand::SetWatchPaths(WatchGuard::default())),
            Command::Configure(ConfigureCommand::MarkUnread { ids: vec![3, 4] }),
        ] {
            assert_round_trip(&command);
        }
        let refs = [
            SourceRef::InstallPackage { key: "k".into() },
            SourceRef::NetworkApp {
                app_identity_id: "app".into(),
            },
            SourceRef::ReachabilityTarget {
                target_id: "t".into(),
            },
            SourceRef::Alert { alert_id: 5 },
            SourceRef::Device {
                device_id: "usb:1".into(),
            },
        ];
        let records: Vec<_> = every_kind()
            .into_iter()
            .zip(refs.into_iter().cycle())
            .enumerate()
            .map(|(id, (kind, source_ref))| EventRecord {
                source_ref: Some(source_ref),
                ..record(id as i64, kind)
            })
            .collect();
        for response in [
            Response::Events(records.clone()),
            Response::UnreadCount(3),
            Response::Settings(EventSettings::default()),
            Response::Ack,
        ] {
            assert_round_trip(&response);
        }
        let json = serde_json::to_string(&records).expect("json encode");
        let back: Vec<EventRecord> = serde_json::from_str(&json).expect("json decode");
        assert_eq!(back, records);
        assert_round_trip(&Topic::Stream);
        assert_round_trip(&Topic::UnreadCount);
        assert_round_trip(&Event::Appended(records[0].clone()));
        assert_round_trip(&Event::UnreadCount(0));
        assert_round_trip(&Event::ReadStateChanged);
    }

    #[test]
    fn list_limit_is_clamped() {
        let range = TimeRange::new(0, 1);
        assert_eq!(EventListQuery::new(range, 0).effective_limit(), 1);
        assert_eq!(
            EventListQuery::new(range, u32::MAX).effective_limit(),
            MAX_EVENTS_LIMIT
        );
    }
}
