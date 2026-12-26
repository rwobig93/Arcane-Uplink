//! Event settings: per-kind enablement, exclusions, throughput and watch-path
//! configuration, and their validation errors.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::*;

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
    /// Entities whose events of a kind are recorded at `Log` or dropped, as
    /// [`Self::excluded_mode`] says, only for kinds where
    /// [`EventKind::supports_exclusions`] holds. Kinds without exclusions
    /// have no entry; edit through [`Self::with_exclusion`] and
    /// [`Self::without_exclusion`], which keep it that way.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exclusions: BTreeMap<EventKind, ExclusionList>,
    /// What an exclusion does to the events it matches.
    #[serde(default, skip_serializing_if = "ExcludedMode::is_default")]
    pub excluded_mode: ExcludedMode,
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
            excluded_mode: ExcludedMode::default(),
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
    excluded_mode: ExcludedMode,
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
            excluded_mode: stored.excluded_mode,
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

    /// Whether an entry of `kind` has the identity `key`. Compares keys
    /// only; whether an event is excluded, patterns included, is
    /// [`ExclusionMatcher::excludes`].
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

    /// Refuses entries of [`EventKind::Other`] kinds that `stored` does not
    /// already hold. Stored ones (from a newer agent) are kept and may be
    /// edited, so this is apart from [`Self::validate`].
    pub fn check_added_exclusions(&self, stored: &EventSettings) -> Result<(), EventSettingsError> {
        for (kind, list) in &self.exclusions {
            if !matches!(kind, EventKind::Other(_)) {
                continue;
            }
            let held: HashSet<&str> = stored
                .exclusions_for(kind)
                .iter()
                .map(|entry| entry.key.as_str())
                .collect();
            if list.iter().any(|entry| !held.contains(entry.key.as_str())) {
                return Err(EventSettingsError::UnknownKindExclusion);
            }
        }
        Ok(())
    }

    fn validate_exclusions(&self) -> Result<(), EventSettingsError> {
        let total: usize = self.exclusions.values().map(ExclusionList::len).sum();
        if total > MAX_TOTAL_EXCLUSIONS {
            return Err(EventSettingsError::TooManyTotalExclusions { count: total });
        }
        let mut compiled_bytes = 0;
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
                let earlier = &list.0[..index];
                let problem = if earlier.iter().any(|other| other.key == entry.key) {
                    Some(ExclusionProblem::Duplicate)
                } else if entry.pattern.is_some()
                    && earlier.iter().any(|other| other.pattern == entry.pattern)
                {
                    Some(ExclusionProblem::DuplicatePattern)
                } else if let Some(problem) = entry.field_problem() {
                    Some(problem)
                } else if let Some(pattern) = &entry.pattern {
                    match ExclusionMatcher::compile_pattern(pattern) {
                        Ok(compiled) => {
                            compiled_bytes += compiled.cost();
                            if compiled_bytes > MAX_EXCLUSION_COMPILED_BYTES {
                                return Err(EventSettingsError::ExclusionsTooLarge);
                            }
                            None
                        }
                        Err(problem) => Some(problem),
                    }
                } else {
                    None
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

/// One exclusion. With a `pattern` it matches events whose
/// [`ExclusionKey::subject`] the pattern matches; without one (entries saved
/// before patterns existed) it matches the entity whose
/// [`ExclusionKey::key`] equals `key`. `label` and `detail` are what the user
/// saw when adding it, kept for display. The serialized names are those of
/// the app-only exclusion this generalises.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityExclusion {
    /// The entry's identity, which editing the pattern never changes: the
    /// [`ExclusionKey::key`] of the entity it was created from (for an app,
    /// its [`crate::network::AppRef::app_identity_id`]), or a
    /// [`ExclusionList::fresh_pattern_key`] for an entry created from a
    /// pattern alone. The shared unknown-process identity cannot be
    /// excluded.
    #[serde(rename = "app_identity_id")]
    pub key: String,
    pub label: String,
    #[serde(default, rename = "exe_path", skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Regex matched against the event's [`ExclusionKey::subject`]; see
    /// [`ExclusionPattern`] for the generated default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

impl EntityExclusion {
    /// An entry without a pattern, matching `key` exactly.
    pub fn new(key: impl Into<String>, label: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            detail,
            pattern: None,
        }
    }

    /// This entry matching `pattern` instead of its key.
    pub fn with_pattern(mut self, pattern: impl Into<String>) -> Self {
        self.pattern = Some(pattern.into());
        self
    }

    /// Why this entry may not be stored, if it may not. Duplicates are
    /// checked by the list. A pattern is compiled to be checked.
    pub fn problem(&self) -> Option<ExclusionProblem> {
        self.field_problem().or_else(|| {
            let pattern = self.pattern.as_ref()?;
            ExclusionMatcher::compile_pattern(pattern).err()
        })
    }

    /// [`Self::problem`] without the pattern.
    fn field_problem(&self) -> Option<ExclusionProblem> {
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

    /// The entry whose identity is `key`.
    pub fn find(&self, key: &str) -> Option<&EntityExclusion> {
        self.0.iter().find(|entry| entry.key == key)
    }

    /// Whether an entry carries exactly `pattern`.
    pub fn contains_pattern(&self, pattern: &str) -> bool {
        self.0
            .iter()
            .any(|entry| entry.pattern.as_deref() == Some(pattern))
    }

    /// Replaces the pattern of the entry `key`, keeping its identity;
    /// returns whether the list changed.
    pub fn set_pattern(&mut self, key: &str, pattern: Option<String>) -> bool {
        match self.0.iter_mut().find(|entry| entry.key == key) {
            Some(entry) if entry.pattern != pattern => {
                entry.pattern = pattern;
                true
            }
            _ => false,
        }
    }

    /// An unused key for an entry created from `pattern` alone:
    /// `pattern:<FNV-1a 64 hex of the pattern>`, plus `-<n>` from 2 up when
    /// that key is taken. Stable across builds, so the same pattern gets the
    /// same key on the agent and in the app.
    pub fn fresh_pattern_key(&self, pattern: &str) -> String {
        let base = Self::pattern_key(pattern);
        let mut key = base.clone();
        let mut n = 1u32;
        while self.contains(&key) {
            n += 1;
            key = format!("{base}-{n}");
        }
        key
    }

    /// `pattern:<FNV-1a 64 hex of the pattern>`, the key of an entry created
    /// from `pattern` alone before any collision suffix.
    pub fn pattern_key(pattern: &str) -> String {
        format!("pattern:{:016x}", Self::fnv1a64(pattern.as_bytes()))
    }

    /// FNV-1a, 64-bit. Hand-written because the standard hashers do not
    /// promise the same output across Rust releases.
    fn fnv1a64(bytes: &[u8]) -> u64 {
        const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        bytes.iter().fold(OFFSET_BASIS, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
        })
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
    PatternEmpty,
    PatternTooLong,
    /// Not a valid regular expression.
    PatternInvalid,
    /// Compiles past [`EXCLUSION_PATTERN_SIZE_LIMIT`].
    PatternTooComplex,
    /// Repeats the pattern of an earlier entry of the same kind.
    DuplicatePattern,
    /// Past [`MAX_TOTAL_EXCLUSIONS`] or [`MAX_EXCLUSION_COMPILED_BYTES`].
    OverBudget,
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
            ExclusionProblem::PathTooLong => {
                write!(f, "has a path longer than {} bytes", limits::MAX_PATH_BYTES)
            }
            ExclusionProblem::PatternEmpty => f.write_str("has an empty pattern"),
            ExclusionProblem::PatternTooLong => write!(
                f,
                "has a pattern longer than {MAX_EXCLUSION_PATTERN_BYTES} bytes"
            ),
            ExclusionProblem::PatternInvalid => {
                f.write_str("has a pattern that is not a valid regular expression")
            }
            ExclusionProblem::PatternTooComplex => f.write_str("has a pattern that is too complex"),
            ExclusionProblem::DuplicatePattern => {
                f.write_str("repeats the pattern of an earlier exclusion")
            }
            ExclusionProblem::OverBudget => f.write_str("is past the total exclusion limits"),
        }
    }
}

/// What happens to an event an exclusion matches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExcludedMode {
    /// Recorded at [`Criticality::Log`]: listed, never unread, and raising
    /// no notification or alert.
    #[default]
    Log,
    /// Dropped before it is recorded.
    Ignore,
}

impl ExcludedMode {
    /// Lowercase name for log lines.
    pub fn id(self) -> &'static str {
        match self {
            ExcludedMode::Log => "log",
            ExcludedMode::Ignore => "ignore",
        }
    }

    fn is_default(&self) -> bool {
        *self == ExcludedMode::default()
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
    #[error("{kind} does not support exclusions")]
    ExclusionsNotSupported { kind: EventKind },
    #[error("{kind} has {count} exclusions; at most {MAX_EXCLUSIONS} are allowed")]
    TooManyExclusions { kind: EventKind, count: usize },
    #[error("{count} exclusions in total; at most {MAX_TOTAL_EXCLUSIONS} are allowed")]
    TooManyTotalExclusions { count: usize },
    #[error(
        "the exclusion patterns need more than {} MiB of memory together; \
         remove or simplify some",
        MAX_EXCLUSION_COMPILED_BYTES / (1024 * 1024)
    )]
    ExclusionsTooLarge,
    #[error("exclusions cannot be added to an event type this service does not know")]
    UnknownKindExclusion,
    #[error("{kind} exclusion {index} {problem}")]
    InvalidExclusion {
        kind: EventKind,
        index: usize,
        problem: ExclusionProblem,
    },
}
