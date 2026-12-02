//! Pure model of the event type settings: grouped rows and the editable draft.

use uplink_proto::events::{
    Criticality, EventKind, EventSettings, EventSettingsError, HardwareClass, KindSetting,
    PathStyle, ThroughputWatch, WatchList, MAX_THROUGHPUT_MBPS, MAX_WATCH_PATHS,
    MIN_THROUGHPUT_MBPS,
};

/// Section of the settings list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TypeGroup {
    Network,
    Installs,
    Updates,
    Devices,
    SystemFiles,
    Reachability,
    Alerts,
}

impl TypeGroup {
    pub const ALL: [TypeGroup; 7] = [
        TypeGroup::Network,
        TypeGroup::Installs,
        TypeGroup::Updates,
        TypeGroup::Devices,
        TypeGroup::SystemFiles,
        TypeGroup::Reachability,
        TypeGroup::Alerts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TypeGroup::Network => "Network",
            TypeGroup::Installs => "Installs",
            TypeGroup::Updates => "Updates",
            TypeGroup::Devices => "Devices and hardware",
            TypeGroup::SystemFiles => "System files",
            TypeGroup::Reachability => "Reachability",
            TypeGroup::Alerts => "Alerts",
        }
    }

    pub fn of(kind: &EventKind) -> Option<TypeGroup> {
        Some(match kind {
            EventKind::NetworkFirstSeen | EventKind::NetworkThroughput => TypeGroup::Network,
            EventKind::InstallAdded
            | EventKind::InstallUpdated
            | EventKind::InstallRemoved
            | EventKind::InstallFailed => TypeGroup::Installs,
            EventKind::AgentUpdateAvailable | EventKind::AgentVersionChanged => TypeGroup::Updates,
            EventKind::DeviceAdded | EventKind::DeviceRemoved | EventKind::HardwareChanged(_) => {
                TypeGroup::Devices
            }
            EventKind::SystemFileChanged => TypeGroup::SystemFiles,
            EventKind::ReachabilityIncident => TypeGroup::Reachability,
            EventKind::AlertFired => TypeGroup::Alerts,
            EventKind::Other(_) => return None,
        })
    }
}

/// What the user sees for one event kind.
pub fn kind_label(kind: &EventKind) -> String {
    match kind {
        EventKind::NetworkFirstSeen => "App seen on the network for the first time".into(),
        EventKind::NetworkThroughput => "High network throughput".into(),
        EventKind::InstallAdded => "Install added".into(),
        EventKind::InstallUpdated => "Install updated".into(),
        EventKind::InstallRemoved => "Install removed".into(),
        EventKind::InstallFailed => "Install failed".into(),
        EventKind::AgentUpdateAvailable => "Agent update available".into(),
        EventKind::AgentVersionChanged => "Agent version changed".into(),
        EventKind::SystemFileChanged => "System file changed".into(),
        EventKind::DeviceAdded => "Device added".into(),
        EventKind::DeviceRemoved => "Device removed".into(),
        EventKind::HardwareChanged(class) => format!("Hardware changed: {}", class_label(*class)),
        EventKind::ReachabilityIncident => "Reachability incident".into(),
        EventKind::AlertFired => "Alert fired".into(),
        EventKind::Other(id) => id.clone(),
    }
}

fn class_label(class: HardwareClass) -> &'static str {
    match class {
        HardwareClass::Gpu => "GPU",
        HardwareClass::Disk => "disk",
        HardwareClass::Nic => "network adapter",
        HardwareClass::Monitor => "monitor",
        HardwareClass::Ram => "memory",
    }
}

/// One-line explanation shown under a row's label.
pub fn kind_description(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::NetworkFirstSeen => "A program makes its first network connection",
        EventKind::NetworkThroughput => {
            "An app's combined upload and download speed is above the threshold"
        }
        EventKind::InstallAdded => "A new program or package appears",
        EventKind::InstallUpdated => "An installed program changes version",
        EventKind::InstallRemoved => "A program or package disappears",
        EventKind::InstallFailed => "An install or update does not complete",
        EventKind::AgentUpdateAvailable => "A newer agent version can be installed",
        EventKind::AgentVersionChanged => "The agent was updated or rolled back",
        EventKind::SystemFileChanged => "A watched system file or folder changes",
        EventKind::DeviceAdded => "A device is plugged in",
        EventKind::DeviceRemoved => "A device is unplugged",
        EventKind::HardwareChanged(_) => "The hardware of this class changes",
        EventKind::ReachabilityIncident => "A monitored target becomes unreachable",
        EventKind::AlertFired => "One of your alert rules fires",
        EventKind::Other(_) => "Reported by a newer agent",
    }
}

pub fn criticality_name(criticality: Criticality) -> &'static str {
    match criticality {
        Criticality::Log => "Log",
        Criticality::Event => "Event",
        Criticality::Alert => "Alert",
    }
}

pub fn criticality_help(criticality: Criticality) -> &'static str {
    match criticality {
        Criticality::Log => "Recorded in the log only.",
        Criticality::Event => "Recorded, counted as unread and shown as a desktop notification.",
        Criticality::Alert => {
            "Recorded, counted as unread and raised as an alert through your alert channels."
        }
    }
}

/// One displayed kind with its current and default settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: EventKind,
    pub group: TypeGroup,
    pub setting: KindSetting,
    pub default: KindSetting,
}

impl Row {
    pub fn is_default(&self) -> bool {
        self.setting == self.default
    }
}

/// A row for every kind this build defines, in display order.
pub fn effective_rows(settings: &EventSettings) -> Vec<Row> {
    let mut rows = Vec::new();
    for group in TypeGroup::ALL {
        for kind in EventKind::known() {
            if TypeGroup::of(&kind) == Some(group) {
                rows.push(Row {
                    group,
                    setting: settings.effective(&kind),
                    default: KindSetting::default_for(&kind),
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
            "Kernel drivers (a .sys file appearing or disappearing)",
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
        WatchList::ExtraPaths => "Extra watch paths",
        WatchList::IgnorePaths => "Ignore paths",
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

    /// Drops the override so the shipped default applies again.
    pub fn reset_kind(&mut self, kind: &EventKind) {
        self.settings.kinds.remove(kind);
    }

    /// Resets every kind this build defines; overrides for unknown kinds stay.
    pub fn reset_all(&mut self) {
        self.settings
            .kinds
            .retain(|kind, _| matches!(kind, EventKind::Other(_)));
        self.reset_threshold();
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
            return Err("This path is already in the list".into());
        }
        if self.paths(list).len() >= MAX_WATCH_PATHS {
            return Err(format!("At most {MAX_WATCH_PATHS} paths are allowed"));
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
                return Err(format!("This path {problem}"));
            }
            Err(error) => {
                return Err(error_message(&error));
            }
        }
        self.paths_mut(list).push(entry.to_owned());
        Ok(())
    }

    pub fn threshold_mbps(&self) -> u32 {
        self.settings.network_throughput.threshold_mbps
    }

    /// Stores a threshold typed by the user; the draft is unchanged when the text is not valid.
    pub fn set_threshold_text(&mut self, raw: &str) -> Result<(), String> {
        let mbps = parse_threshold(raw)?;
        self.settings.network_throughput.threshold_mbps = mbps;
        Ok(())
    }

    pub fn reset_threshold(&mut self) {
        self.settings.network_throughput = ThroughputWatch::default();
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
            KindSetting::new(false, Criticality::Event)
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
    fn invalid_thresholds_are_rejected_and_leave_the_draft_alone() {
        let mut draft = Draft::default();
        for bad in ["0", "100001", "abc", "", "-5", "1.5"] {
            assert!(draft.set_threshold_text(bad).is_err(), "{bad}");
        }
        assert_eq!(draft.threshold_mbps(), 500);
    }

    #[test]
    fn the_payload_carries_the_threshold_and_reset_restores_it() {
        let mut draft = Draft::default();
        draft.set_threshold_text(" 100000 ").unwrap();
        assert_eq!(
            draft.payload().unwrap().network_throughput.threshold_mbps,
            100_000
        );
        assert!(!draft.all_default());
        draft.set_threshold_text("1").unwrap();
        draft.reset_threshold();
        assert_eq!(draft.threshold_mbps(), 500);
        assert!(draft.all_default());
    }

    #[test]
    fn the_range_error_is_plain_text() {
        let message = error_message(&EventSettingsError::ThroughputOutOfRange { mbps: 0 });
        assert!(message.contains("Mbps") && !message.contains("Mb/s"));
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
}
