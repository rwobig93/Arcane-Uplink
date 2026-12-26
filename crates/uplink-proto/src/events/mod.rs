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
    /// exclusions only: a request whose
    /// `system_files` differ from the stored ones, or that turns
    /// [`EventKind::SystemFileChanged`] off or lowers it, or that changes
    /// [`EventSettings::excluded_mode`] while the stored or requested
    /// settings exclude anything from `SystemFileChanged`, or that adds,
    /// removes or changes the pattern of a `SystemFileChanged` exclusion, is
    /// refused with `BadRequest`; those changes go through
    /// [`Self::SetWatchPaths`].
    SetSettings(EventSettings),
    /// Machine-wide and privileged: the system-file watch, the
    /// [`EventKind::SystemFileChanged`] setting and exclusions, and the
    /// excluded mode. Responds with the stored [`EventSettings`].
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
    /// Replaces [`EventSettings::excluded_mode`].
    pub excluded_mode: Option<ExcludedMode>,
    /// Replaces the [`EventKind::SystemFileChanged`] entry of
    /// [`EventSettings::exclusions`]; an empty list removes it. Validated
    /// like [`EventSettings::validate`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_file_exclusions: Option<ExclusionList>,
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
        if let Some(mode) = self.excluded_mode {
            settings.excluded_mode = mode;
        }
        if let Some(list) = &self.system_file_exclusions {
            if list.is_empty() {
                settings.exclusions.remove(&EventKind::SystemFileChanged);
            } else {
                settings
                    .exclusions
                    .insert(EventKind::SystemFileChanged, list.clone());
            }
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
    /// by. Every kind has one; the `Option` leaves room for a kind that
    /// cannot be excluded. Changes to the [`EventKind::SystemFileChanged`]
    /// exclusions need elevation (see [`ConfigureCommand::SetSettings`]).
    pub fn exclusion_subject(&self) -> Option<ExclusionSubject> {
        Some(match self {
            EventKind::NetworkFirstSeen | EventKind::NetworkThroughput => ExclusionSubject::App,
            EventKind::NetworkServiceFirstSeen => ExclusionSubject::Service,
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => ExclusionSubject::Package,
            EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => {
                ExclusionSubject::Device
            }
            EventKind::ReachabilityIncident => ExclusionSubject::Target,
            EventKind::AgentServiceChanged => ExclusionSubject::Component,
            EventKind::SystemFileChanged => ExclusionSubject::Path,
            EventKind::AgentUpdateAvailable | EventKind::AgentVersionChanged => {
                ExclusionSubject::Release
            }
            EventKind::EntityAction => ExclusionSubject::Action,
            EventKind::Other(_) => ExclusionSubject::Source,
        })
    }

    /// Whether [`EventSettings::exclusions`] may hold entries for this kind.
    pub fn supports_exclusions(&self) -> bool {
        self.exclusion_subject().is_some()
    }
}

/// What an exclusion of an event kind names. New variants go last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExclusionSubject {
    App,
    Service,
    Package,
    Device,
    Target,
    Component,
    /// A watched system file or folder.
    Path,
    /// An Arcane Uplink release.
    Release,
    /// An entity action and what it acted on.
    Action,
    /// The source of an event kind from a newer agent.
    Source,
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
            ExclusionSubject::Path => "path",
            ExclusionSubject::Release => "release",
            ExclusionSubject::Action => "action",
            ExclusionSubject::Source => "source",
        }
    }
}

/// Source name of the events the agent raises about its own releases.
pub const AGENT_SOURCE: &str = "arcane-uplink";

/// The entity an event is about, as derived by [`ExclusionKey::of`]. The
/// agent derives it from a draft and the app from the stored record, so both
/// sides match on the same `key` and `subject`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionKey {
    /// Opaque stable identifier, the match key of an [`EntityExclusion`]
    /// without a pattern. Kinds without an entity identifier use
    /// [`ExclusionList::pattern_key`] of [`Self::pattern`].
    pub key: String,
    /// Name to show; falls back to the key.
    pub label: String,
    /// Extra display fact such as a program path.
    pub detail: Option<String>,
    /// The text an [`EntityExclusion::pattern`] is matched against, `None`
    /// when the event has none (patterns then never match it):
    ///
    /// - apps: the program path, followed by `|<service>` when the event
    ///   names the service the program runs (its `systemd_unit` field, else
    ///   its `services` field verbatim);
    /// - services: the same `<program path>|<service>`;
    /// - packages: the install location (the event's path) when known, else
    ///   the package key;
    /// - devices: the device id (the instance path on Windows);
    /// - reachability targets: the target's address (its `remote_host`
    ///   field), `None` on events recorded before they carried it;
    /// - components: the component name;
    /// - system files: the event's path, else its `file_path` field;
    /// - releases: `arcane-uplink/<version>`, or `arcane-uplink` without a
    ///   version;
    /// - entity actions: `<action>/<target>`, or `<action>` without a
    ///   target;
    /// - kinds from a newer agent: the event's path, else the kind id.
    pub subject: Option<String>,
    /// The default pattern for `subject`, `None` when it is `None`:
    /// [`ExclusionPattern::for_path`] for paths,
    /// [`ExclusionPattern::for_service`] for services and
    /// [`ExclusionPattern::for_literal`] for the rest.
    pub pattern: Option<String>,
}

/// An exclusion subject and the generator of its default pattern.
enum SubjectText<'a> {
    /// A filesystem path.
    Path(&'a str),
    /// A program path and the service it runs.
    Service(&'a str, &'a str),
    /// Any other identifier, matched literally.
    Literal(String),
}

impl SubjectText<'_> {
    fn text(&self) -> String {
        match self {
            SubjectText::Path(path) => (*path).to_owned(),
            SubjectText::Service(program, service) => format!("{program}|{service}"),
            SubjectText::Literal(text) => text.clone(),
        }
    }

    fn pattern(&self) -> String {
        match self {
            SubjectText::Path(path) => ExclusionPattern::for_path(path),
            SubjectText::Service(program, service) => {
                ExclusionPattern::for_service(program, service)
            }
            SubjectText::Literal(text) => ExclusionPattern::for_literal(text),
        }
    }
}

impl ExclusionKey {
    /// The entity an event of `kind` is about. `None` when the kind has no
    /// excludable entity or the event carries no entity (for example a
    /// service lifecycle change, which is not about one component). `path`
    /// is the event's [`EventRecord::path`].
    pub fn of(
        kind: &EventKind,
        source_ref: Option<&SourceRef>,
        fields: &[EventField],
        path: Option<&str>,
    ) -> Option<Self> {
        let value = |name: &str| {
            fields
                .iter()
                .find(|entry| entry.key == name)
                .map(|entry| entry.value.trim())
                .filter(|value| !value.is_empty())
        };
        let path = path.filter(|path| !path.is_empty());
        match kind.exclusion_subject()? {
            ExclusionSubject::App | ExclusionSubject::Service => {
                let id = match source_ref {
                    Some(SourceRef::NetworkApp { app_identity_id }) => app_identity_id.as_str(),
                    _ => value(field::APP_ID)?,
                };
                let exe_path = value(field::EXE_PATH);
                let name = value(field::APP_NAME).or_else(|| exe_path.and_then(file_name));
                let service = value(field::SYSTEMD_UNIT).or_else(|| value(field::SERVICES));
                let subject = path.or(exe_path).map(|program| match service {
                    Some(service) => SubjectText::Service(program, service),
                    None => SubjectText::Path(program),
                });
                Some(Self::entity(id, name, exe_path, subject))
            }
            ExclusionSubject::Package => {
                let key = match source_ref {
                    Some(SourceRef::InstallPackage { key }) => key.as_str(),
                    _ => return None,
                };
                let subject = match path {
                    Some(path) => SubjectText::Path(path),
                    None => SubjectText::Literal(key.to_owned()),
                };
                Some(Self::entity(
                    key,
                    value(field::PACKAGE_NAME),
                    None,
                    Some(subject),
                ))
            }
            ExclusionSubject::Device => {
                let id = match source_ref {
                    Some(SourceRef::Device { device_id }) => device_id.as_str(),
                    _ => value(field::DEVICE_ID)?,
                };
                let subject = SubjectText::Literal(id.to_owned());
                Some(Self::entity(
                    id,
                    value(field::DEVICE_NAME),
                    None,
                    Some(subject),
                ))
            }
            ExclusionSubject::Target => {
                let id = match source_ref {
                    Some(SourceRef::ReachabilityTarget { target_id }) => target_id.as_str(),
                    _ => value(field::TARGET)?,
                };
                let address = value(field::REMOTE_HOST);
                let subject = address.map(|address| SubjectText::Literal(address.to_owned()));
                Some(Self::entity(id, value(field::TARGET), None, subject))
            }
            ExclusionSubject::Component => {
                let health = matches!(value(field::SERVICE_STATUS), Some("degraded" | "recovered"));
                let component = value(field::COMPONENT)?;
                let subject = SubjectText::Literal(component.to_owned());
                health.then(|| Self::entity(component, None, None, Some(subject)))
            }
            ExclusionSubject::Path => {
                let file = path.or_else(|| value(field::FILE_PATH))?;
                Some(Self::by_pattern(
                    file_name(file),
                    Some(file),
                    SubjectText::Path(file),
                ))
            }
            ExclusionSubject::Release => {
                let release = match value(field::VERSION) {
                    Some(version) => format!("{AGENT_SOURCE}/{version}"),
                    None => AGENT_SOURCE.to_owned(),
                };
                Some(Self::by_pattern(None, None, SubjectText::Literal(release)))
            }
            ExclusionSubject::Action => {
                let action = value(field::ACTION)?;
                let text = match value(field::TARGET) {
                    Some(target) => format!("{action}/{target}"),
                    None => action.to_owned(),
                };
                Some(Self::by_pattern(None, None, SubjectText::Literal(text)))
            }
            ExclusionSubject::Source => {
                let subject = match path {
                    Some(path) => SubjectText::Path(path),
                    None => SubjectText::Literal(kind.id().into_owned()),
                };
                Some(Self::by_pattern(None, None, subject))
            }
        }
        .filter(|found| !found.key.is_empty())
    }

    /// An entity with its own identifier.
    fn entity(
        key: &str,
        name: Option<&str>,
        detail: Option<&str>,
        subject: Option<SubjectText<'_>>,
    ) -> Self {
        Self {
            key: key.to_owned(),
            label: name.unwrap_or(key).to_owned(),
            detail: detail.map(str::to_owned),
            subject: subject.as_ref().map(SubjectText::text),
            pattern: subject.as_ref().map(SubjectText::pattern),
        }
    }

    /// An entity without an identifier of its own, keyed by its default
    /// pattern and named by `name`, else by its subject.
    fn by_pattern(name: Option<&str>, detail: Option<&str>, subject: SubjectText<'_>) -> Self {
        let text = subject.text();
        let pattern = subject.pattern();
        Self {
            key: ExclusionList::pattern_key(&pattern),
            label: name.map_or_else(|| text.clone(), str::to_owned),
            detail: detail.map(str::to_owned),
            subject: Some(text),
            pattern: Some(pattern),
        }
    }

    /// The settings entry that excludes this entity by its key.
    pub fn into_exclusion(self) -> EntityExclusion {
        EntityExclusion::new(self.key, self.label, self.detail)
    }

    /// The settings entry that excludes this entity by its default pattern,
    /// or by its key when it has no subject.
    pub fn into_pattern_exclusion(self) -> EntityExclusion {
        let pattern = self.pattern.clone();
        let entry = self.into_exclusion();
        match pattern {
            Some(pattern) => entry.with_pattern(pattern),
            None => entry,
        }
    }
}

/// The last component of a Windows or Unix path.
fn file_name(path: &str) -> Option<&str> {
    path.rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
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

/// Refusal for changing the System file changed exclusions, or what
/// exclusions do while it has any, without an elevated token. Shared so
/// clients can recognise the reason.
pub const NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES: &str =
    "changing System file changed exclusions, or what exclusions do while it has any, can hide \
     changes to watched system files and requires an elevated administrator token";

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

mod exclusion_pattern;
mod matcher;
mod settings;
pub use exclusion_pattern::ExclusionPattern;
pub use matcher::{
    CompiledPattern, ExclusionMatcher, SkippedExclusion, EXCLUSION_PATTERN_SIZE_LIMIT,
    MAX_EXCLUSION_COMPILED_BYTES, MAX_EXCLUSION_PATTERN_BYTES, MAX_TOTAL_EXCLUSIONS,
};
pub use settings::*;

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
mod tests;
