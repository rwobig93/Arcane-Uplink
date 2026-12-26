//! Pure model of the event type settings: grouped rows and the editable draft.

use std::collections::BTreeSet;

use uplink_proto::events::{
    Criticality, DirectionWatch, EntityExclusion, EventKind, EventSettings, EventSettingsError,
    ExclusionList, ExclusionMatcher, ExclusionProblem, KindSetting, NetworkFirstSeenOptions,
    PathProblem, PathStyle, ThroughputDirection, ThroughputWatch, WatchGuard, WatchList,
    MAX_EXCLUSIONS, MAX_EXCLUSION_LABEL_BYTES, MAX_EXCLUSION_PATTERN_BYTES, MAX_THROUGHPUT_MBPS,
    MAX_WATCH_PATHS, MIN_THROUGHPUT_MBPS,
};

use crate::copy::event_kind_label;
use crate::kit::search_field;

/// The throughput directions in display order.
pub const DIRECTIONS: [ThroughputDirection; 3] = [
    ThroughputDirection::Combined,
    ThroughputDirection::Inbound,
    ThroughputDirection::Outbound,
];

pub fn direction_label(direction: ThroughputDirection) -> &'static str {
    match direction {
        ThroughputDirection::Combined => "Combined",
        ThroughputDirection::Inbound => "Inbound",
        ThroughputDirection::Outbound => "Outbound",
    }
}

const OPTION_KEY_PREFIX: &str = "events.types.option.";

/// Section of the settings list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TypeGroup {
    Network,
    Installs,
    Updates,
    Devices,
    SystemFiles,
    Reachability,
}

impl TypeGroup {
    pub const ALL: [TypeGroup; 6] = [
        TypeGroup::Network,
        TypeGroup::Installs,
        TypeGroup::Updates,
        TypeGroup::Devices,
        TypeGroup::SystemFiles,
        TypeGroup::Reachability,
    ];

    /// Persisted `ui_state` key of one kind's option body, so rows expand independently.
    pub fn option_key(kind: &EventKind) -> String {
        format!("{OPTION_KEY_PREFIX}{}", kind.id())
    }

    /// Whether a `ui_state` key addresses a kind's option body.
    pub fn is_option_key(key: &str) -> bool {
        key.starts_with(OPTION_KEY_PREFIX)
    }

    /// Persisted `ui_state` key of the group's whole section, separate from the option bodies.
    pub fn section_key(self) -> &'static str {
        match self {
            TypeGroup::Network => "events.types.section.network",
            TypeGroup::Installs => "events.types.section.installs",
            TypeGroup::Updates => "events.types.section.updates",
            TypeGroup::Devices => "events.types.section.devices",
            TypeGroup::SystemFiles => "events.types.section.system_files",
            TypeGroup::Reachability => "events.types.section.reachability",
        }
    }

    /// Whether the option body stored under `key` is open before the user has toggled it; the
    /// view and the toggle handler both use this so a stored value and the fallback agree.
    pub fn option_default_open(key: &str) -> bool {
        EventKind::known()
            .iter()
            .find(|kind| Self::option_key(kind) == key)
            .and_then(Self::of)
            .is_some_and(Self::default_open)
    }

    /// Every collapsible on the page with its default open state: the group sections and the
    /// option bodies of the kinds that render one.
    pub fn collapsibles() -> Vec<(String, bool)> {
        let sections = TypeGroup::ALL
            .into_iter()
            .map(|group| (group.section_key().to_owned(), group.section_default_open()));
        let options = EventKind::known()
            .into_iter()
            .filter(kind_has_options)
            .map(|kind| {
                let key = Self::option_key(&kind);
                let default_open = Self::option_default_open(&key);
                (key, default_open)
            });
        sections.chain(options).collect()
    }

    /// Sections are open before the user has collapsed them.
    pub fn section_default_open(self) -> bool {
        true
    }

    /// Whether the group's configuration is open before the user has toggled it.
    pub fn default_open(self) -> bool {
        !self.has_options()
    }

    /// Whether one of the group's kinds carries configuration beyond its switch and level.
    pub fn has_options(self) -> bool {
        matches!(self, TypeGroup::Network | TypeGroup::SystemFiles)
    }

    /// Groups whose configuration starts collapsed.
    pub fn collapsed_by_default() -> Vec<TypeGroup> {
        TypeGroup::ALL
            .into_iter()
            .filter(|group| !group.default_open())
            .collect()
    }

    pub fn label(self) -> &'static str {
        match self {
            TypeGroup::Network => "Network",
            TypeGroup::Installs => "Installs",
            TypeGroup::Updates => "Arcane Uplink",
            TypeGroup::Devices => "Devices and hardware",
            TypeGroup::SystemFiles => "System files",
            TypeGroup::Reachability => "Reachability",
        }
    }

    pub fn of(kind: &EventKind) -> Option<TypeGroup> {
        Some(match kind {
            EventKind::NetworkFirstSeen
            | EventKind::NetworkServiceFirstSeen
            | EventKind::NetworkThroughput => TypeGroup::Network,
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => TypeGroup::Installs,
            EventKind::AgentUpdateAvailable
            | EventKind::AgentVersionChanged
            | EventKind::AgentServiceChanged
            | EventKind::EntityAction => TypeGroup::Updates,
            EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => {
                TypeGroup::Devices
            }
            EventKind::SystemFileChanged => TypeGroup::SystemFiles,
            EventKind::ReachabilityIncident => TypeGroup::Reachability,
            EventKind::Other(_) => return None,
        })
    }
}

/// Whether the kind has configuration shown under its row.
pub fn kind_has_options(kind: &EventKind) -> bool {
    NetworkFirstSeenOptions::applies_to(kind)
        || kind.supports_exclusions()
        || matches!(
            kind,
            EventKind::NetworkThroughput | EventKind::SystemFileChanged
        )
}

/// One-line explanation shown under a row's label.
pub fn kind_description(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::NetworkFirstSeen => "An app (not a service) makes its first network connection",
        EventKind::NetworkServiceFirstSeen => "A service makes its first network connection",
        EventKind::NetworkThroughput => "An app's network speed is above a threshold",
        EventKind::InstallAdded => "A new program or package appears",
        EventKind::InstallUpdated => "An installed program changes version",
        EventKind::InstallRemoved => "A program or package disappears",
        EventKind::InstallFailed => "An install or update does not complete",
        EventKind::AgentUpdateAvailable => "A newer version of Arcane Uplink can be installed",
        EventKind::AgentVersionChanged => "Arcane Uplink was updated or rolled back",
        EventKind::SystemFileChanged => "A watched system file or folder changes",
        EventKind::DeviceAdded => "A device is connected",
        EventKind::DeviceRemoved => "A device is disconnected",
        EventKind::HardwareChanged(_) => "The hardware of this type changes",
        EventKind::ReachabilityIncident => "A monitored target becomes unreachable",
        EventKind::AgentServiceChanged => {
            "The Arcane Uplink service starts, stops, loses its connection or degrades"
        }
        EventKind::EntityAction => {
            "Arcane Uplink ended a process, controlled a service, deleted or inspected files"
        }
        EventKind::Other(_) => "Reported by a newer version of the Arcane Uplink service",
    }
}

/// One displayed kind with its current and default settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: EventKind,
    pub group: TypeGroup,
    pub setting: KindSetting,
    pub default: KindSetting,
    /// The kind's ignore-system-processes option, if it has one, is at its
    /// default; "Reset to default" restores it with the setting and keeps the
    /// exclusions.
    pub options_default: bool,
    /// Labels of the entities excluded from this kind, in list order.
    pub excluded: Vec<String>,
}

impl Row {
    pub fn is_default(&self) -> bool {
        self.setting == self.default && self.options_default
    }

    /// Whether every term of the query appears in the label, description, group name or the
    /// label of an excluded entity.
    pub fn matches(&self, query: &str) -> bool {
        let haystack = format!(
            "{} {} {} {}",
            event_kind_label(&self.kind),
            kind_description(&self.kind),
            self.group.label(),
            self.excluded.join(" ")
        );
        search_field::matches(query, &haystack)
    }
}

/// A row for every kind this build defines, in display order.
pub fn effective_rows(settings: &EventSettings) -> Vec<Row> {
    let default_options = NetworkFirstSeenOptions::default();
    let mut rows = Vec::new();
    for group in TypeGroup::ALL {
        for kind in EventKind::known() {
            if TypeGroup::of(&kind) == Some(group) {
                rows.push(Row {
                    group,
                    setting: settings.effective(&kind),
                    default: KindSetting::default_for(&kind),
                    options_default: settings.network_first_seen.ignores_system(&kind)
                        == default_options.ignores_system(&kind),
                    excluded: settings
                        .exclusions_for(&kind)
                        .iter()
                        .map(|entry| entry.label.clone())
                        .collect(),
                    kind,
                });
            }
        }
    }
    rows
}

/// Names of the system files and folders the agent always watches on this OS.
pub fn curated_paths() -> &'static [&'static str] {
    if cfg!(windows) {
        &[
            "Hosts file",
            "Kernel drivers (.sys files added or removed)",
            "Scheduled tasks",
            "Startup folder for all users",
        ]
    } else {
        &[
            "/etc/passwd",
            "/etc/shadow",
            "/etc/group",
            "/etc/sudoers",
            "/etc/sudoers.d",
            "/etc/hosts",
            "/etc/ssh/sshd_config",
            "/etc/crontab",
            "/etc/cron.d",
            "/etc/systemd/system",
            "/etc/ld.so.preload",
        ]
    }
}

pub fn list_label(list: WatchList) -> &'static str {
    match list {
        WatchList::ExtraPaths => "Extra files and folders to watch",
        WatchList::IgnorePaths => "Files and folders to ignore",
    }
}

/// The settings being edited.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    settings: EventSettings,
}

impl Draft {
    pub fn new(settings: EventSettings) -> Self {
        Self { settings }
    }

    pub fn settings(&self) -> &EventSettings {
        &self.settings
    }

    pub fn rows(&self) -> Vec<Row> {
        effective_rows(&self.settings)
    }

    pub fn set_enabled(&mut self, kind: &EventKind, enabled: bool) {
        let current = self.settings.effective(kind);
        self.settings
            .kinds
            .insert(kind.clone(), KindSetting::new(enabled, current.criticality));
    }

    pub fn set_criticality(&mut self, kind: &EventKind, criticality: Criticality) {
        let current = self.settings.effective(kind);
        self.settings
            .kinds
            .insert(kind.clone(), KindSetting::new(current.enabled, criticality));
    }

    /// Whether first connections of system processes are dropped for `kind`.
    pub fn ignores_system(&self, kind: &EventKind) -> bool {
        self.settings.network_first_seen.ignores_system(kind)
    }

    pub fn set_ignore_system(&mut self, kind: &EventKind, ignore: bool) {
        self.settings
            .network_first_seen
            .set_ignores_system(kind, ignore);
    }

    /// Drops the override so the shipped default applies again, including
    /// the kind's ignore-system-processes option. Exclusions stay.
    pub fn reset_kind(&mut self, kind: &EventKind) {
        self.settings.kinds.remove(kind);
        let default = NetworkFirstSeenOptions::default().ignores_system(kind);
        self.set_ignore_system(kind, default);
    }

    /// Resets every kind this build defines; overrides for unknown kinds stay.
    pub fn reset_all(&mut self) {
        let unknown = |kind: &EventKind| matches!(kind, EventKind::Other(_));
        self.settings.kinds.retain(|kind, _| unknown(kind));
        self.settings.network_first_seen = NetworkFirstSeenOptions::default();
        self.reset_threshold();
    }

    /// The apps excluded from `kind`.
    pub fn exclusions(&self, kind: &EventKind) -> &ExclusionList {
        self.settings.exclusions_for(kind)
    }

    /// Excludes `entry` from `kind`; unchanged when it is already excluded.
    pub fn add_exclusion(&mut self, kind: &EventKind, entry: EntityExclusion) {
        self.settings = self.settings.with_exclusion(kind, entry);
    }

    /// Removes the excluded app at `index` of `kind`'s list; an index past
    /// the end changes nothing.
    pub fn remove_exclusion(&mut self, kind: &EventKind, index: usize) {
        if let Some(entry) = self.exclusions(kind).get(index) {
            let app = entry.key.clone();
            self.settings = self.settings.without_exclusion(kind, &app);
        }
    }

    /// Gives the entry `key` of `kind` the pattern `pattern`, keeping its identity; returns
    /// whether the draft changed.
    pub fn set_pattern(&mut self, kind: &EventKind, key: &str, pattern: &str) -> bool {
        let mut list = self.exclusions(kind).clone();
        let changed = list.set_pattern(key, Some(pattern.to_owned()));
        if changed {
            self.settings.exclusions.insert(kind.clone(), list);
        }
        changed
    }

    /// Moves the edits made since `base` onto `fresh`: whatever the user did not change takes
    /// the value of `fresh`, so changes made elsewhere survive the next save.
    pub fn rebase(&mut self, base: &EventSettings, fresh: &EventSettings) {
        let edited = std::mem::replace(&mut self.settings, fresh.clone());
        let out = &mut self.settings;

        let kinds: BTreeSet<&EventKind> = base.kinds.keys().chain(edited.kinds.keys()).collect();
        for kind in kinds {
            if edited.effective(kind) != base.effective(kind) {
                match edited.kinds.get(kind) {
                    Some(setting) => out.kinds.insert(kind.clone(), *setting),
                    None => out.kinds.remove(kind),
                };
            }
        }

        let paths = &mut out.system_files;
        rebase_paths(
            &mut paths.extra_paths,
            &base.system_files.extra_paths,
            &edited.system_files.extra_paths,
        );
        rebase_paths(
            &mut paths.ignore_paths,
            &base.system_files.ignore_paths,
            &edited.system_files.ignore_paths,
        );

        let watch = &mut out.network_throughput;
        for (target, before, after) in [
            (
                &mut watch.combined,
                base.network_throughput.combined,
                edited.network_throughput.combined,
            ),
            (
                &mut watch.inbound,
                base.network_throughput.inbound,
                edited.network_throughput.inbound,
            ),
            (
                &mut watch.outbound,
                base.network_throughput.outbound,
                edited.network_throughput.outbound,
            ),
        ] {
            keep_edit(&mut target.enabled, before.enabled, after.enabled);
            keep_edit(
                &mut target.threshold_mbps,
                before.threshold_mbps,
                after.threshold_mbps,
            );
        }

        let options = &mut out.network_first_seen;
        keep_edit(
            &mut options.ignore_system_apps,
            base.network_first_seen.ignore_system_apps,
            edited.network_first_seen.ignore_system_apps,
        );
        keep_edit(
            &mut options.ignore_system_services,
            base.network_first_seen.ignore_system_services,
            edited.network_first_seen.ignore_system_services,
        );

        let excluding: BTreeSet<&EventKind> = base
            .exclusions
            .keys()
            .chain(edited.exclusions.keys())
            .collect();
        for kind in excluding {
            rebase_exclusions(out, kind, base, &edited);
        }
    }

    pub fn all_default(&self) -> bool {
        self.rows().iter().all(Row::is_default) && self.threshold_is_default()
    }

    pub fn paths(&self, list: WatchList) -> &[String] {
        match list {
            WatchList::ExtraPaths => &self.settings.system_files.extra_paths,
            WatchList::IgnorePaths => &self.settings.system_files.ignore_paths,
        }
    }

    fn paths_mut(&mut self, list: WatchList) -> &mut Vec<String> {
        match list {
            WatchList::ExtraPaths => &mut self.settings.system_files.extra_paths,
            WatchList::IgnorePaths => &mut self.settings.system_files.ignore_paths,
        }
    }

    /// Appends a trimmed entry after the same checks the agent applies.
    pub fn add_path(&mut self, list: WatchList, raw: &str) -> Result<(), String> {
        self.add_path_for(list, raw, PathStyle::native())
    }

    pub fn add_path_for(
        &mut self,
        list: WatchList,
        raw: &str,
        style: PathStyle,
    ) -> Result<(), String> {
        let entry = raw.trim();
        if self.paths(list).iter().any(|existing| existing == entry) {
            return Err("That path is already in the list.".into());
        }
        if self.paths(list).len() >= MAX_WATCH_PATHS {
            return Err(format!("You can add up to {MAX_WATCH_PATHS} paths."));
        }
        // Checked on its own so a problem elsewhere in the lists is not blamed on this input.
        let mut alone = EventSettings {
            kinds: Default::default(),
            ..Default::default()
        };
        match list {
            WatchList::ExtraPaths => &mut alone.system_files.extra_paths,
            WatchList::IgnorePaths => &mut alone.system_files.ignore_paths,
        }
        .push(entry.to_owned());
        match alone.validate_for(style) {
            Ok(()) => {}
            Err(EventSettingsError::InvalidEntry { problem, .. }) => {
                return Err(match problem {
                    PathProblem::NotAbsolute => {
                        "Enter the full path, starting from the drive letter or /.".to_owned()
                    }
                    other => format!("This path {other}."),
                });
            }
            Err(error) => {
                return Err(error_message(&error));
            }
        }
        self.paths_mut(list).push(entry.to_owned());
        Ok(())
    }

    pub fn watch(&self, direction: ThroughputDirection) -> DirectionWatch {
        *self.settings.network_throughput.direction(direction)
    }

    fn watch_mut(&mut self, direction: ThroughputDirection) -> &mut DirectionWatch {
        let watch = &mut self.settings.network_throughput;
        match direction {
            ThroughputDirection::Combined => &mut watch.combined,
            ThroughputDirection::Inbound => &mut watch.inbound,
            ThroughputDirection::Outbound => &mut watch.outbound,
        }
    }

    pub fn threshold_mbps(&self, direction: ThroughputDirection) -> u32 {
        self.watch(direction).threshold_mbps
    }

    pub fn set_direction_enabled(&mut self, direction: ThroughputDirection, enabled: bool) {
        self.watch_mut(direction).enabled = enabled;
    }

    /// Stores a threshold typed by the user; the draft is unchanged when the text is not valid.
    pub fn set_threshold_text(
        &mut self,
        direction: ThroughputDirection,
        raw: &str,
    ) -> Result<(), String> {
        let mbps = parse_threshold(raw)?;
        self.watch_mut(direction).threshold_mbps = mbps;
        Ok(())
    }

    /// Restores one direction's switch and threshold.
    pub fn reset_direction(&mut self, direction: ThroughputDirection) {
        *self.watch_mut(direction) = *ThroughputWatch::default().direction(direction);
    }

    pub fn reset_threshold(&mut self) {
        self.settings.network_throughput = ThroughputWatch::default();
    }

    pub fn direction_is_default(&self, direction: ThroughputDirection) -> bool {
        self.watch(direction) == *ThroughputWatch::default().direction(direction)
    }

    pub fn threshold_is_default(&self) -> bool {
        self.settings.network_throughput == ThroughputWatch::default()
    }

    pub fn remove_path(&mut self, list: WatchList, index: usize) {
        let paths = self.paths_mut(list);
        if index < paths.len() {
            paths.remove(index);
        }
    }

    /// The payload for `SetSettings`: every existing override plus the changes.
    pub fn payload(&self) -> Result<EventSettings, EventSettingsError> {
        self.settings.validate()?;
        Ok(self.settings.clone())
    }

    /// Splits the draft against the stored settings into the ordinary settings
    /// call and the administrator-only watch call. The agent refuses changed
    /// paths, a disabled or lowered System file changed and changed System file
    /// changed exclusions in `SetSettings`, so the first call carries the stored
    /// values for those.
    pub fn plan(&self, stored: &EventSettings) -> Result<SavePlan, EventSettingsError> {
        self.settings.validate()?;
        let paths_changed = self.settings.system_files != stored.system_files;
        let wanted = self.settings.effective(&EventKind::SystemFileChanged);
        let current = stored.effective(&EventKind::SystemFileChanged);
        let silenced =
            (current.enabled && !wanted.enabled) || wanted.criticality < current.criticality;
        let wanted_exclusions = self.settings.exclusions_for(&EventKind::SystemFileChanged);
        let exclusions_changed =
            wanted_exclusions != stored.exclusions_for(&EventKind::SystemFileChanged);

        let mut settings = self.settings.clone();
        if paths_changed {
            settings.system_files = stored.system_files.clone();
        }
        if silenced {
            copy_system_file_changed(&mut settings, stored);
        }
        if exclusions_changed {
            copy_system_file_exclusions(&mut settings, stored);
        }
        let watch = (paths_changed || silenced || exclusions_changed).then(|| WatchGuard {
            system_files: paths_changed.then(|| self.settings.system_files.clone()),
            system_file_changed: silenced.then_some(wanted),
            excluded_mode: None,
            system_file_exclusions: exclusions_changed.then(|| wanted_exclusions.clone()),
        });
        Ok(SavePlan {
            settings: (settings != *stored).then_some(settings),
            watch,
        })
    }

    /// Puts the watched paths, the System file changed setting and its exclusions back to
    /// `stored`.
    pub fn revert_watch_to(&mut self, stored: &EventSettings) {
        self.settings.system_files = stored.system_files.clone();
        copy_system_file_changed(&mut self.settings, stored);
        copy_system_file_exclusions(&mut self.settings, stored);
    }
}

fn keep_edit<T: PartialEq>(target: &mut T, before: T, after: T) {
    if before != after {
        *target = after;
    }
}

/// Applies the additions and removals made between `base` and `edited`.
fn rebase_paths(target: &mut Vec<String>, base: &[String], edited: &[String]) {
    target.retain(|path| edited.contains(path) || !base.contains(path));
    for path in edited {
        if !base.contains(path) && !target.contains(path) {
            target.push(path.clone());
        }
    }
}

/// Entry by entry, so only an exclusion the user removed here is ever dropped.
fn rebase_exclusions(
    target: &mut EventSettings,
    kind: &EventKind,
    base: &EventSettings,
    edited: &EventSettings,
) {
    let before = base.exclusions_for(kind);
    let after = edited.exclusions_for(kind);
    if before == after {
        return;
    }
    let mut entries: Vec<EntityExclusion> = target.exclusions_for(kind).iter().cloned().collect();
    entries.retain(|entry| after.find(&entry.key).is_some() || before.find(&entry.key).is_none());
    for entry in after.iter() {
        if before.find(&entry.key) == Some(entry) {
            continue;
        }
        match entries.iter_mut().find(|kept| kept.key == entry.key) {
            Some(kept) => *kept = entry.clone(),
            None => entries.push(entry.clone()),
        }
    }
    if entries.is_empty() {
        target.exclusions.remove(kind);
    } else {
        target
            .exclusions
            .insert(kind.clone(), entries.into_iter().collect());
    }
}

fn copy_system_file_changed(target: &mut EventSettings, from: &EventSettings) {
    match from.kinds.get(&EventKind::SystemFileChanged) {
        Some(setting) => target.kinds.insert(EventKind::SystemFileChanged, *setting),
        None => target.kinds.remove(&EventKind::SystemFileChanged),
    };
}

fn copy_system_file_exclusions(target: &mut EventSettings, from: &EventSettings) {
    match from.exclusions.get(&EventKind::SystemFileChanged) {
        Some(list) => target
            .exclusions
            .insert(EventKind::SystemFileChanged, list.clone()),
        None => target.exclusions.remove(&EventKind::SystemFileChanged),
    };
}

/// The calls one save makes, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePlan {
    /// `SetSettings`: kinds, thresholds, options and exclusions.
    pub settings: Option<EventSettings>,
    /// `SetWatchPaths`: the paths, and System file changed when it is turned off or lowered or
    /// its exclusions change.
    pub watch: Option<WatchGuard>,
}

impl SavePlan {
    pub fn is_empty(&self) -> bool {
        self.settings.is_none() && self.watch.is_none()
    }
}

/// Why `text` cannot be the pattern of the entry `own_key` in `list` (`None` for an entry that
/// is not in the list yet), as a sentence for the user.
pub fn pattern_problem(list: &ExclusionList, own_key: Option<&str>, text: &str) -> Option<String> {
    let problem = match ExclusionMatcher::compile_pattern(text) {
        Err(problem) => problem,
        Ok(_)
            if list
                .iter()
                .any(|e| Some(e.key.as_str()) != own_key && e.pattern.as_deref() == Some(text)) =>
        {
            ExclusionProblem::DuplicatePattern
        }
        Ok(_) => return None,
    };
    Some(match problem {
        ExclusionProblem::PatternEmpty => "Enter a pattern, or remove this exclusion.".to_owned(),
        ExclusionProblem::PatternTooLong => {
            format!("A pattern can be up to {MAX_EXCLUSION_PATTERN_BYTES} bytes long.")
        }
        ExclusionProblem::PatternTooComplex => "This pattern is too complex.".to_owned(),
        ExclusionProblem::DuplicatePattern => {
            "Another exclusion already uses this pattern.".to_owned()
        }
        _ => "This is not a valid regular expression.".to_owned(),
    })
}

/// The label stored with an entry created from `pattern`: the pattern, cut to the label limit.
pub fn pattern_label(pattern: &str) -> String {
    let mut end = pattern.len().min(MAX_EXCLUSION_LABEL_BYTES);
    while !pattern.is_char_boundary(end) {
        end -= 1;
    }
    pattern[..end].to_owned()
}

fn threshold_problem() -> String {
    format!(
        "Throughput threshold must be a whole number from {MIN_THROUGHPUT_MBPS} to \
         {MAX_THROUGHPUT_MBPS} Mbps."
    )
}

/// Parses the threshold text with the same bounds the service enforces.
pub fn parse_threshold(raw: &str) -> Result<u32, String> {
    match raw.trim().parse::<u32>() {
        Ok(mbps) if (MIN_THROUGHPUT_MBPS..=MAX_THROUGHPUT_MBPS).contains(&mbps) => Ok(mbps),
        _ => Err(threshold_problem()),
    }
}

/// Plain-language text for a settings validation failure.
pub fn error_message(error: &EventSettingsError) -> String {
    match error {
        EventSettingsError::ThroughputOutOfRange { .. } => threshold_problem(),
        EventSettingsError::ExclusionsNotSupported { kind } => {
            format!("{} cannot have exclusions.", event_kind_label(kind))
        }
        EventSettingsError::TooManyExclusions { kind, .. } => format!(
            "{} can have up to {MAX_EXCLUSIONS} exclusions.",
            event_kind_label(kind)
        ),
        EventSettingsError::InvalidExclusion { kind, problem, .. } => {
            format!("An exclusion for {} {problem}.", event_kind_label(kind))
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(draft: &mut Draft, list: WatchList, raw: &str) -> Result<(), String> {
        draft.add_path_for(list, raw, PathStyle::Unix)
    }

    #[test]
    fn rows_cover_every_known_kind_once() {
        let rows = effective_rows(&EventSettings::default());
        let kinds: Vec<_> = rows.iter().map(|row| row.kind.clone()).collect();
        let mut expected = EventKind::known();
        let mut sorted = kinds.clone();
        sorted.sort();
        expected.sort();
        assert_eq!(sorted, expected);
        assert!(rows.iter().all(Row::is_default));
    }

    #[test]
    fn rows_use_defaults_for_missing_keys() {
        let settings = EventSettings {
            kinds: Default::default(),
            ..Default::default()
        };
        let rows = effective_rows(&settings);
        let removed = rows
            .iter()
            .find(|row| row.kind == EventKind::DeviceRemoved)
            .unwrap();
        assert_eq!(removed.setting, KindSetting::new(true, Criticality::Log));
        let fired = rows
            .iter()
            .find(|row| row.kind == EventKind::ReachabilityIncident)
            .unwrap();
        assert_eq!(fired.setting, KindSetting::new(true, Criticality::Notify));
    }

    #[test]
    fn reset_restores_defaults() {
        let mut draft = Draft::new(EventSettings::default());
        draft.set_enabled(&EventKind::NetworkFirstSeen, false);
        draft.set_criticality(&EventKind::InstallAdded, Criticality::Alert);
        assert!(!draft.all_default());
        draft.reset_kind(&EventKind::NetworkFirstSeen);
        assert!(!draft.all_default());
        draft.reset_all();
        assert!(draft.all_default());
    }

    fn row(draft: &Draft, kind: &EventKind) -> Row {
        draft
            .rows()
            .into_iter()
            .find(|row| row.kind == *kind)
            .unwrap()
    }

    #[test]
    fn ignore_system_starts_on_and_each_reset_turns_it_back_on() {
        let app = EventKind::NetworkFirstSeen;
        let service = EventKind::NetworkServiceFirstSeen;
        let mut draft = Draft::default();
        assert!(draft.ignores_system(&app) && draft.ignores_system(&service));
        draft.set_ignore_system(&app, false);
        draft.set_ignore_system(&service, false);
        assert!(!draft.ignores_system(&app));
        assert!(!row(&draft, &app).is_default());
        assert!(!draft.all_default());
        assert!(
            !draft
                .payload()
                .unwrap()
                .network_first_seen
                .ignore_system_apps
        );

        draft.reset_kind(&app);
        assert!(draft.ignores_system(&app));
        assert!(row(&draft, &app).is_default());
        assert!(!draft.ignores_system(&service), "other kind untouched");
        draft.reset_kind(&EventKind::InstallAdded);
        assert!(!draft.ignores_system(&service));

        draft.reset_all();
        assert!(draft.ignores_system(&service));
        assert!(draft.all_default());
    }

    #[test]
    fn an_ignore_system_change_is_an_ordinary_settings_save() {
        let plan = plan_of(|draft| {
            draft.set_ignore_system(&EventKind::NetworkServiceFirstSeen, false);
        });
        assert!(plan.watch.is_none());
        let settings = plan.settings.unwrap();
        assert!(!settings.network_first_seen.ignore_system_services);
        assert!(settings.network_first_seen.ignore_system_apps);
    }

    #[test]
    fn a_change_keeps_existing_overrides_and_adds_only_its_own() {
        let mut settings = EventSettings {
            kinds: Default::default(),
            ..Default::default()
        };
        settings.kinds.insert(
            EventKind::InstallFailed,
            KindSetting::new(true, Criticality::Alert),
        );
        let mut draft = Draft::new(settings);
        draft.set_enabled(&EventKind::NetworkFirstSeen, false);
        let payload = draft.payload().unwrap();
        assert_eq!(payload.kinds.len(), 2);
        assert_eq!(
            payload.kinds[&EventKind::InstallFailed],
            KindSetting::new(true, Criticality::Alert)
        );
        assert_eq!(
            payload.kinds[&EventKind::NetworkFirstSeen],
            KindSetting::new(false, Criticality::Notify)
        );
    }

    #[test]
    fn relative_paths_are_rejected() {
        let mut draft = Draft::default();
        assert!(unix(&mut draft, WatchList::ExtraPaths, "etc/hosts").is_err());
        assert!(unix(&mut draft, WatchList::ExtraPaths, "  ").is_err());
        assert!(draft.paths(WatchList::ExtraPaths).is_empty());
        assert!(unix(&mut draft, WatchList::ExtraPaths, " /etc/hosts ").is_ok());
        assert_eq!(draft.paths(WatchList::ExtraPaths), ["/etc/hosts"]);
    }

    #[test]
    fn path_messages_are_plain_sentences() {
        let mut draft = Draft::default();
        assert_eq!(
            unix(&mut draft, WatchList::ExtraPaths, "etc/hosts"),
            Err("Enter the full path, starting from the drive letter or /.".to_owned())
        );
        unix(&mut draft, WatchList::ExtraPaths, "/etc/hosts").unwrap();
        assert_eq!(
            unix(&mut draft, WatchList::ExtraPaths, "/etc/hosts"),
            Err("That path is already in the list.".to_owned())
        );
        let message = unix(&mut draft, WatchList::ExtraPaths, "/a b").unwrap_err();
        assert_eq!(message, "This path contains an invalid character.");
    }

    #[test]
    fn duplicates_are_rejected() {
        let mut draft = Draft::default();
        unix(&mut draft, WatchList::IgnorePaths, "/var/log").unwrap();
        assert!(unix(&mut draft, WatchList::IgnorePaths, "/var/log").is_err());
    }

    #[test]
    fn the_sixty_fifth_entry_is_rejected() {
        let mut draft = Draft::default();
        for index in 0..MAX_WATCH_PATHS {
            unix(&mut draft, WatchList::ExtraPaths, &format!("/p/{index}")).unwrap();
        }
        assert!(unix(&mut draft, WatchList::ExtraPaths, "/p/last").is_err());
        assert_eq!(draft.paths(WatchList::ExtraPaths).len(), MAX_WATCH_PATHS);
    }

    #[test]
    fn rows_include_the_throughput_kind_in_the_network_group() {
        let rows = effective_rows(&EventSettings::default());
        let row = rows
            .iter()
            .find(|row| row.kind == EventKind::NetworkThroughput)
            .unwrap();
        assert_eq!(row.group, TypeGroup::Network);
    }

    #[test]
    fn there_are_six_groups_and_none_is_alerts() {
        assert_eq!(TypeGroup::ALL.len(), 6);
        assert!(TypeGroup::ALL.iter().all(|g| g.label() != "Alerts"));
    }

    #[test]
    fn section_keys_are_unique_and_distinct_from_option_keys() {
        let section: std::collections::HashSet<_> =
            TypeGroup::ALL.iter().map(|g| g.section_key()).collect();
        assert_eq!(section.len(), 6);
        for group in TypeGroup::ALL {
            assert!(!TypeGroup::is_option_key(group.section_key()));
            assert!(group.section_default_open());
        }
    }

    #[test]
    fn option_keys_are_per_kind() {
        let first = TypeGroup::option_key(&EventKind::NetworkFirstSeen);
        let throughput = TypeGroup::option_key(&EventKind::NetworkThroughput);
        assert_ne!(first, throughput);
        assert!(TypeGroup::is_option_key(&first));
    }

    fn toggled(config: &mut crate::config::UiConfig, kind: &EventKind, open: bool) -> bool {
        let key = TypeGroup::option_key(kind);
        let default = TypeGroup::option_default_open(&key);
        config.set_ui_state_bool(&key, open, default);
        config.ui_state_bool(&key, default)
    }

    #[test]
    fn option_bodies_collapse_and_expand_from_either_default() {
        let mut config = crate::config::UiConfig::default();
        for kind in [EventKind::InstallAdded, EventKind::NetworkThroughput] {
            let key = TypeGroup::option_key(&kind);
            let start = TypeGroup::option_default_open(&key);
            assert_eq!(config.ui_state_bool(&key, start), start);
            assert_eq!(toggled(&mut config, &kind, !start), !start);
            assert_eq!(toggled(&mut config, &kind, start), start);
            assert_eq!(toggled(&mut config, &kind, !start), !start);
        }
    }

    #[test]
    fn option_defaults_follow_the_kind_group() {
        let open = |kind: EventKind| TypeGroup::option_default_open(&TypeGroup::option_key(&kind));
        assert!(open(EventKind::InstallAdded));
        assert!(open(EventKind::ReachabilityIncident));
        assert!(!open(EventKind::NetworkThroughput));
        assert!(!open(EventKind::SystemFileChanged));
    }

    #[test]
    fn only_network_and_system_files_start_collapsed() {
        assert_eq!(
            TypeGroup::collapsed_by_default(),
            [TypeGroup::Network, TypeGroup::SystemFiles]
        );
    }

    #[test]
    fn invalid_thresholds_are_rejected_and_leave_the_draft_alone() {
        let mut draft = Draft::default();
        for direction in DIRECTIONS {
            let before = draft.threshold_mbps(direction);
            for bad in ["0", "100001", "abc", "", "-5", "1.5"] {
                assert!(draft.set_threshold_text(direction, bad).is_err(), "{bad}");
            }
            assert_eq!(draft.threshold_mbps(direction), before);
        }
    }

    #[test]
    fn directions_are_edited_independently() {
        let mut draft = Draft::default();
        draft
            .set_threshold_text(ThroughputDirection::Inbound, "250")
            .unwrap();
        assert_eq!(draft.threshold_mbps(ThroughputDirection::Inbound), 250);
        assert_eq!(draft.threshold_mbps(ThroughputDirection::Combined), 1000);
        assert_eq!(draft.threshold_mbps(ThroughputDirection::Outbound), 500);
        assert!(!draft.direction_is_default(ThroughputDirection::Inbound));
        assert!(draft.direction_is_default(ThroughputDirection::Combined));
        assert!(draft.direction_is_default(ThroughputDirection::Outbound));
    }

    #[test]
    fn a_disabled_direction_is_dirty_and_still_validates() {
        let mut draft = Draft::default();
        draft.set_direction_enabled(ThroughputDirection::Outbound, false);
        assert!(!draft.direction_is_default(ThroughputDirection::Outbound));
        assert!(draft.payload().is_ok());
        let mut settings = EventSettings::default();
        settings.network_throughput.inbound = DirectionWatch::new(false, 0);
        assert!(Draft::new(settings.clone()).payload().is_ok());
        settings.network_throughput.inbound.enabled = true;
        assert!(Draft::new(settings).payload().is_err());
    }

    #[test]
    fn the_payload_carries_each_direction_and_reset_restores_defaults() {
        let mut draft = Draft::default();
        draft
            .set_threshold_text(ThroughputDirection::Combined, " 100000 ")
            .unwrap();
        draft.set_direction_enabled(ThroughputDirection::Inbound, false);
        draft
            .set_threshold_text(ThroughputDirection::Outbound, "7")
            .unwrap();
        let watch = draft.payload().unwrap().network_throughput;
        assert_eq!(watch.combined, DirectionWatch::new(true, 100_000));
        assert_eq!(watch.inbound, DirectionWatch::new(false, 500));
        assert_eq!(watch.outbound, DirectionWatch::new(true, 7));
        assert!(!draft.all_default());

        draft.reset_direction(ThroughputDirection::Inbound);
        assert!(draft.direction_is_default(ThroughputDirection::Inbound));
        assert!(!draft.threshold_is_default());
        draft.reset_threshold();
        assert_eq!(draft.threshold_mbps(ThroughputDirection::Combined), 1000);
        assert_eq!(draft.threshold_mbps(ThroughputDirection::Inbound), 500);
        assert_eq!(draft.threshold_mbps(ThroughputDirection::Outbound), 500);
        assert!(draft.all_default());
    }

    #[test]
    fn the_range_error_is_plain_text() {
        let message = error_message(&EventSettingsError::ThroughputOutOfRange { mbps: 0 });
        assert!(message.contains("Mbps") && !message.contains("Mb/s"));
    }

    const NATIVE_PATH: &str = if cfg!(windows) {
        "C:\\srv\\data"
    } else {
        "/srv/data"
    };

    fn plan_of(edit: impl FnOnce(&mut Draft)) -> SavePlan {
        let stored = EventSettings::default();
        let mut draft = Draft::new(stored.clone());
        edit(&mut draft);
        draft.plan(&stored).unwrap()
    }

    #[test]
    fn an_unchanged_draft_sends_nothing() {
        assert!(plan_of(|_| {}).is_empty());
    }

    #[test]
    fn a_kind_change_sends_only_set_settings() {
        let plan = plan_of(|draft| {
            draft.set_enabled(&EventKind::InstallAdded, false);
            draft.set_criticality(&EventKind::DeviceAdded, Criticality::Log);
            draft
                .set_threshold_text(ThroughputDirection::Combined, "800")
                .unwrap();
        });
        assert!(plan.watch.is_none());
        let settings = plan.settings.unwrap();
        assert!(!settings.effective(&EventKind::InstallAdded).enabled);
        assert_eq!(settings.network_throughput.combined.threshold_mbps, 800);
    }

    #[test]
    fn a_path_change_sends_only_set_watch_paths() {
        let plan = plan_of(|draft| {
            draft.add_path(WatchList::ExtraPaths, NATIVE_PATH).unwrap();
        });
        assert!(plan.settings.is_none());
        let guard = plan.watch.unwrap();
        assert_eq!(guard.system_files.unwrap().extra_paths, [NATIVE_PATH]);
        assert!(guard.system_file_changed.is_none());
    }

    #[test]
    fn kinds_and_paths_together_send_both_with_stored_paths_in_the_first() {
        let plan = plan_of(|draft| {
            draft.set_enabled(&EventKind::InstallAdded, false);
            draft.add_path(WatchList::IgnorePaths, NATIVE_PATH).unwrap();
        });
        let settings = plan.settings.unwrap();
        assert!(settings.system_files.ignore_paths.is_empty());
        assert!(!settings.effective(&EventKind::InstallAdded).enabled);
        assert!(plan.watch.is_some());
    }

    #[test]
    fn silencing_system_file_changed_goes_to_set_watch_paths() {
        for edit in [
            (|d: &mut Draft| d.set_enabled(&EventKind::SystemFileChanged, false)) as fn(&mut Draft),
            |d| d.set_criticality(&EventKind::SystemFileChanged, Criticality::Event),
        ] {
            let plan = plan_of(edit);
            assert!(plan.settings.is_none());
            let guard = plan.watch.unwrap();
            assert!(guard.system_files.is_none());
            assert!(guard.system_file_changed.is_some());
        }
    }

    #[test]
    fn silencing_leaves_the_stored_setting_in_set_settings() {
        let plan = plan_of(|draft| {
            draft.set_enabled(&EventKind::SystemFileChanged, false);
            draft.set_enabled(&EventKind::InstallAdded, false);
        });
        let settings = plan.settings.unwrap();
        assert_eq!(
            settings.effective(&EventKind::SystemFileChanged),
            KindSetting::default_for(&EventKind::SystemFileChanged)
        );
    }

    #[test]
    fn raising_system_file_changed_stays_in_set_settings() {
        let plan = plan_of(|draft| {
            draft.set_criticality(&EventKind::SystemFileChanged, Criticality::Alert);
        });
        assert!(plan.watch.is_none());
        assert!(plan.settings.is_some());
    }

    #[test]
    fn reverting_the_watch_part_keeps_other_changes() {
        let stored = EventSettings::default();
        let mut draft = Draft::new(stored.clone());
        unix(&mut draft, WatchList::ExtraPaths, "/srv/data").unwrap();
        draft.set_enabled(&EventKind::SystemFileChanged, false);
        draft.set_enabled(&EventKind::InstallAdded, false);
        draft.revert_watch_to(&stored);
        assert!(draft.paths(WatchList::ExtraPaths).is_empty());
        assert!(!draft.settings().effective(&EventKind::InstallAdded).enabled);
        assert!(
            draft
                .settings()
                .effective(&EventKind::SystemFileChanged)
                .enabled
        );
    }

    #[test]
    fn ignore_entries_stay_in_the_payload() {
        let mut draft = Draft::default();
        unix(&mut draft, WatchList::IgnorePaths, "/etc/*.bak").unwrap();
        let payload = draft.settings().clone();
        assert_eq!(payload.system_files.ignore_paths, ["/etc/*.bak"]);
        draft.remove_path(WatchList::IgnorePaths, 0);
        assert!(draft.paths(WatchList::IgnorePaths).is_empty());
    }

    fn with_excluded(ids: &[&str]) -> EventSettings {
        ids.iter().fold(EventSettings::default(), |settings, id| {
            settings.with_exclusion(
                &EventKind::NetworkThroughput,
                uplink_proto::events::EntityExclusion::new(*id, format!("{id}.exe"), None),
            )
        })
    }

    fn excluded_ids(draft: &Draft) -> Vec<String> {
        draft
            .exclusions(&EventKind::NetworkThroughput)
            .iter()
            .map(|entry| entry.key.clone())
            .collect()
    }

    #[test]
    fn removing_an_exclusion_by_index_keeps_the_others() {
        let kind = EventKind::NetworkThroughput;
        let mut draft = Draft::new(with_excluded(&["app-1", "app-2", "app-3"]));

        draft.remove_exclusion(&kind, 1);
        assert_eq!(excluded_ids(&draft), ["app-1", "app-3"]);
        draft.remove_exclusion(&kind, 9);
        assert_eq!(excluded_ids(&draft), ["app-1", "app-3"]);
        draft.remove_exclusion(&kind, 0);
        draft.remove_exclusion(&kind, 0);
        assert!(draft.settings().exclusions.is_empty());
        assert!(draft.all_default());
    }

    #[test]
    fn reset_kind_and_reset_all_keep_the_exclusions() {
        let kind = EventKind::NetworkThroughput;
        let mut draft = Draft::new(with_excluded(&["app-1", "app-2"]));
        assert!(draft.all_default(), "nothing to reset");
        draft.set_enabled(&kind, false);
        draft.reset_kind(&kind);
        assert_eq!(excluded_ids(&draft), ["app-1", "app-2"]);
        assert!(row(&draft, &kind).is_default());

        draft.set_enabled(&kind, false);
        draft.reset_all();
        assert_eq!(excluded_ids(&draft), ["app-1", "app-2"]);
        assert!(draft.all_default());
    }

    #[test]
    fn rebasing_keeps_changes_from_both_sides() {
        let kind = EventKind::NetworkThroughput;
        let base = with_excluded(&["app-1", "app-2"]);
        let mut draft = Draft::new(base.clone());
        draft.remove_exclusion(&kind, 0);
        draft.set_enabled(&EventKind::InstallAdded, false);
        let fresh = base.with_exclusion(&kind, EntityExclusion::new("app-3", "three.exe", None));
        let mut fresh = fresh;
        fresh.excluded_mode = uplink_proto::events::ExcludedMode::Ignore;
        fresh.network_throughput.inbound.threshold_mbps = 42;

        draft.rebase(&base, &fresh);
        assert_eq!(excluded_ids(&draft), ["app-2", "app-3"]);
        let merged = draft.settings();
        assert!(!merged.effective(&EventKind::InstallAdded).enabled);
        assert_eq!(merged.excluded_mode, fresh.excluded_mode);
        assert_eq!(merged.network_throughput.inbound.threshold_mbps, 42);
    }

    #[test]
    fn exclusions_travel_in_set_settings_only_when_changed() {
        let stored = with_excluded(&["app-1", "app-2"]);
        let draft = Draft::new(stored.clone());
        assert!(draft.plan(&stored).unwrap().is_empty());

        let mut draft = Draft::new(stored.clone());
        draft.remove_exclusion(&EventKind::NetworkThroughput, 0);
        let plan = draft.plan(&stored).unwrap();
        assert!(plan.watch.is_none());
        let settings = plan.settings.unwrap();
        assert!(!settings.is_excluded(&EventKind::NetworkThroughput, "app-1"));
        assert!(settings.is_excluded(&EventKind::NetworkThroughput, "app-2"));
    }

    #[test]
    fn exclusion_errors_are_plain_sentences() {
        let kind = EventKind::NetworkThroughput;
        let message = error_message(&EventSettingsError::TooManyExclusions {
            kind: kind.clone(),
            count: MAX_EXCLUSIONS + 1,
        });
        assert!(message.starts_with("High network throughput"), "{message}");
        assert!(message.ends_with('.'), "{message}");
        let message = error_message(&EventSettingsError::InvalidExclusion {
            kind,
            index: 0,
            problem: uplink_proto::events::ExclusionProblem::UnknownProcess,
        });
        assert!(message.contains("cannot be excluded"), "{message}");
    }

    #[test]
    fn every_kind_has_options_now_that_every_kind_takes_exclusions() {
        for kind in [
            EventKind::NetworkThroughput,
            EventKind::InstallAdded,
            EventKind::ReachabilityIncident,
            EventKind::AgentUpdateAvailable,
            EventKind::AgentVersionChanged,
            EventKind::EntityAction,
            EventKind::SystemFileChanged,
        ] {
            assert!(kind_has_options(&kind), "{kind}");
        }
    }

    fn file_exclusion(name: &str) -> EntityExclusion {
        EntityExclusion::new(format!("file-{name}"), name, None)
            .with_pattern(format!("^/etc/{name}$"))
    }

    #[test]
    fn a_system_file_exclusion_change_goes_to_set_watch_paths_with_the_stored_list_kept() {
        let kind = EventKind::SystemFileChanged;
        let stored = EventSettings::default().with_exclusion(&kind, file_exclusion("hosts"));
        let mut draft = Draft::new(stored.clone());
        draft.add_exclusion(&kind, file_exclusion("passwd"));
        draft.set_enabled(&EventKind::InstallAdded, false);
        let plan = draft.plan(&stored).unwrap();

        let settings = plan.settings.expect("the kind change");
        assert_eq!(settings.exclusions_for(&kind), stored.exclusions_for(&kind));
        assert!(!settings.effective(&EventKind::InstallAdded).enabled);
        let guard = plan.watch.expect("the exclusion change");
        assert_eq!(
            guard.system_file_exclusions.as_ref(),
            Some(draft.exclusions(&kind))
        );
        assert!(guard.system_files.is_none() && guard.system_file_changed.is_none());

        let mut emptied = Draft::new(stored.clone());
        emptied.remove_exclusion(&kind, 0);
        let plan = emptied.plan(&stored).unwrap();
        assert!(plan.settings.is_none());
        assert_eq!(
            plan.watch.unwrap().system_file_exclusions,
            Some(ExclusionList::default())
        );

        let mut other_kind = Draft::new(stored.clone());
        other_kind.add_exclusion(
            &EventKind::InstallAdded,
            EntityExclusion::new("pkg", "Pkg", None),
        );
        let plan = other_kind.plan(&stored).unwrap();
        assert!(
            plan.watch.is_none(),
            "another kind's exclusions stay ordinary"
        );
        assert_eq!(
            plan.settings.unwrap().exclusions_for(&kind),
            stored.exclusions_for(&kind)
        );
    }

    #[test]
    fn reverting_the_watch_part_restores_the_system_file_exclusions() {
        let kind = EventKind::SystemFileChanged;
        let stored = EventSettings::default().with_exclusion(&kind, file_exclusion("hosts"));
        let mut draft = Draft::new(stored.clone());
        draft.remove_exclusion(&kind, 0);
        draft.add_exclusion(
            &EventKind::InstallAdded,
            EntityExclusion::new("pkg", "Pkg", None),
        );
        draft.revert_watch_to(&stored);
        assert_eq!(draft.exclusions(&kind), stored.exclusions_for(&kind));
        assert!(draft
            .settings()
            .is_excluded(&EventKind::InstallAdded, "pkg"));
    }

    #[test]
    fn search_finds_a_kind_by_an_excluded_entity_label() {
        let settings = EventSettings::default().with_exclusion(
            &EventKind::InstallAdded,
            uplink_proto::events::EntityExclusion::new("k", "Zebra Tool", None),
        );
        let rows = effective_rows(&settings);
        let added = rows
            .iter()
            .find(|r| r.kind == EventKind::InstallAdded)
            .unwrap();
        let updated = rows
            .iter()
            .find(|r| r.kind == EventKind::InstallUpdated)
            .unwrap();
        assert_eq!(added.excluded, ["Zebra Tool"]);
        assert!(added.matches("zebra"));
        assert!(!updated.matches("zebra"));
    }

    #[test]
    fn row_search_matches_label_description_and_group() {
        let rows = effective_rows(&EventSettings::default());
        let row = |kind: EventKind| rows.iter().find(|row| row.kind == kind).unwrap();
        let service = row(EventKind::NetworkServiceFirstSeen);
        assert!(service.matches("service"));
        assert!(service.matches("connection"));
        assert!(row(EventKind::InstallAdded).matches("installs"));
        assert!(service.matches("network"));
        assert!(service.matches("NETWORK SERVICE"));
        assert!(!service.matches("network throughput"));
        assert!(!service.matches("installs"));
        assert!(service.matches(""));
        assert!(service.matches("   "));
    }

    #[test]
    fn pattern_problems_are_plain_sentences_and_ignore_the_entry_itself() {
        let list: ExclusionList = [
            EntityExclusion::new("a", "A", None).with_pattern("^one$"),
            EntityExclusion::new("b", "B", None),
        ]
        .into_iter()
        .collect();
        assert_eq!(pattern_problem(&list, Some("a"), "^two$"), None);
        assert_eq!(pattern_problem(&list, Some("a"), "^one$"), None);
        assert!(pattern_problem(&list, Some("b"), "^one$")
            .unwrap()
            .contains("already uses"));
        assert!(pattern_problem(&list, None, "(")
            .unwrap()
            .contains("not a valid"));
        assert!(pattern_problem(&list, None, "").unwrap().contains("Enter"));
        let long = "a".repeat(MAX_EXCLUSION_PATTERN_BYTES + 1);
        assert!(pattern_problem(&list, None, &long).unwrap().contains("512"));
        assert!(pattern_problem(&list, None, "(a{1000}){1000}")
            .unwrap()
            .contains("too complex"));
    }

    #[test]
    fn a_pattern_label_is_cut_on_a_character_boundary() {
        let text = "é".repeat(MAX_EXCLUSION_LABEL_BYTES);
        let label = pattern_label(&text);
        assert!(label.len() <= MAX_EXCLUSION_LABEL_BYTES);
        assert!(text.starts_with(&label));
        assert_eq!(pattern_label("^x$"), "^x$");
    }

    #[test]
    fn setting_a_pattern_keeps_the_key_and_converts_a_legacy_entry() {
        let kind = EventKind::NetworkFirstSeen;
        let stored = EventSettings::default().with_exclusion(
            &kind,
            EntityExclusion::new("app-1", "one.exe", Some("/opt/one".into())),
        );
        let mut draft = Draft::new(stored);
        assert!(draft.set_pattern(&kind, "app-1", "^/opt/one$"));
        assert!(!draft.set_pattern(&kind, "app-1", "^/opt/one$"));
        assert!(!draft.set_pattern(&kind, "missing", "^x$"));
        let entry = draft.exclusions(&kind).find("app-1").unwrap();
        assert_eq!(entry.pattern.as_deref(), Some("^/opt/one$"));
        assert_eq!(entry.label, "one.exe");
        assert_eq!(draft.exclusions(&kind).len(), 1);
    }

    #[test]
    fn a_system_file_pattern_edit_goes_to_set_watch_paths_with_the_stored_list_kept() {
        let kind = EventKind::SystemFileChanged;
        let stored = EventSettings::default().with_exclusion(&kind, file_exclusion("hosts"));
        let mut draft = Draft::new(stored.clone());
        assert!(draft.set_pattern(&kind, "file-hosts", "^/etc/hosts.*$"));
        let plan = draft.plan(&stored).unwrap();
        assert!(plan.settings.is_none());
        let guard = plan.watch.expect("the pattern change");
        let sent = guard.system_file_exclusions.expect("the list");
        assert_eq!(
            sent.find("file-hosts").unwrap().pattern.as_deref(),
            Some("^/etc/hosts.*$")
        );
    }
}
