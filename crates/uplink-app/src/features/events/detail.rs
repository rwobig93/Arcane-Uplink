//! The event detail dialog: everything the service captured about one event.

use iced::widget::{column, row, space, text};
use std::net::IpAddr;

use iced::{Alignment, Element, Length};
use time::UtcOffset;
use uplink_core::{DisplayPath, LookupKind, SafeUrl};
use uplink_host::shell_actions::UrlBuilder;
use uplink_proto::events::{
    field, EntityExclusion, EventKind, EventRecord, EventSettings, ExclusionKey, ExclusionList,
    ExclusionMatcher, ExclusionSubject, WatchGuard,
};

use super::fields;
use super::lib::{is_unread, GoToTarget};
use super::types::pattern_problem;
use super::view::criticality_tone;
use super::Message;
use crate::copy::{event_kind_label, CriticalityLabels};
use crate::format::time::{format_absolute, format_absolute_at};
use crate::kit::badge::Badge;
use crate::kit::field_list::{field_row, FieldList, COLUMN_GAP, LABEL_WIDTH};
use crate::kit::focus_button::focus_button;
use crate::kit::form::small_button;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Section;
use crate::kit::tooltip::Tooltip;
use crate::theme::{ButtonKind, Palette};

/// Which event the dialog shows, and what was learned about its path when it opened.
///
/// The opened record is kept so a reload that drops the row (for example under
/// "Unread only" once the event is read) does not close the dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub id: i64,
    pub record: EventRecord,
    pub path_available: bool,
    /// Whether the existing path is a directory, which changes the button wording.
    pub path_is_dir: bool,
    pub exclusion: ExclusionState,
    /// Why the settings could not be read, shown while the state is `Unavailable`.
    pub unavailable_reason: Option<String>,
}

impl Detail {
    pub fn new(record: EventRecord) -> Self {
        Self {
            id: record.id,
            record,
            path_available: false,
            path_is_dir: false,
            exclusion: ExclusionState::Unknown,
            unavailable_reason: None,
        }
    }

    /// The exclusion this event can add, if it offers one.
    pub fn target(&self) -> Option<ExclusionTarget> {
        ExclusionTarget::from_record(&self.record)
    }
}

/// Whether the app of the open event is excluded from its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionState {
    /// The settings have not been read yet.
    Unknown,
    Available,
    Excluded,
    Saving,
    /// The settings could not be read; the action is not offered.
    Unavailable,
}

/// The app an event is about, and the kind whose events it can be excluded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionTarget {
    pub kind: EventKind,
    pub key: ExclusionKey,
    /// The entry that excludes the entity by its key alone.
    pub entry: EntityExclusion,
}

/// A stored exclusion and the settings the service holds after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionSaved {
    pub settings: EventSettings,
    pub entry: EntityExclusion,
}

/// The request that stores one exclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExclusionChange {
    /// `SetSettings` with the stored settings and the new entry.
    Settings(EventSettings, EntityExclusion),
    /// `SetWatchPaths` with the System file changed list; the service refuses those
    /// exclusions in `SetSettings` and asks for administrator approval here.
    Privileged(WatchGuard, EntityExclusion),
}

impl ExclusionTarget {
    /// `None` unless the kind supports exclusions and the record names an entity that may be
    /// excluded.
    pub fn from_record(record: &EventRecord) -> Option<Self> {
        let key = ExclusionKey::of(
            &record.kind,
            record.source_ref.as_ref(),
            &record.fields,
            record.path.as_deref(),
        )?;
        let entry = key.clone().into_exclusion();
        entry.problem().is_none().then(|| Self {
            kind: record.kind.clone(),
            key,
            entry,
        })
    }

    /// The text the pattern is matched against, when the event has one.
    pub fn subject(&self) -> Option<&str> {
        self.key.subject.as_deref()
    }

    /// The generated pattern for the subject, which the dialog starts with.
    pub fn default_pattern(&self) -> Option<&str> {
        self.key.pattern.as_deref()
    }

    /// Whether the settings exclude this event, by key or by any pattern.
    pub fn is_excluded_by(&self, settings: &EventSettings) -> bool {
        ExclusionMatcher::compile(settings)
            .0
            .excludes(&self.kind, &self.key)
    }

    /// The entry for `pattern`: keyed by the entity when it has its own key, else by a fresh
    /// pattern key. `None` excludes by key alone.
    fn entry_for(&self, list: &ExclusionList, pattern: Option<&str>) -> EntityExclusion {
        let Some(pattern) = pattern else {
            return self.entry.clone();
        };
        let keyed_by_pattern = self
            .default_pattern()
            .is_some_and(|default| self.key.key == ExclusionList::pattern_key(default));
        let key = if keyed_by_pattern {
            list.fresh_pattern_key(pattern)
        } else {
            self.key.key.clone()
        };
        EntityExclusion::new(key, self.entry.label.clone(), self.entry.detail.clone())
            .with_pattern(pattern)
    }

    /// The request that adds the exclusion to `current`, or why `pattern` cannot be used.
    pub fn plan(
        &self,
        current: &EventSettings,
        pattern: Option<&str>,
    ) -> Result<ExclusionChange, String> {
        let list = current.exclusions_for(&self.kind);
        if let Some(pattern) = pattern {
            if let Some(problem) = pattern_problem(list, None, pattern) {
                return Err(problem);
            }
        }
        let entry = self.entry_for(list, pattern);
        if self.kind == EventKind::SystemFileChanged {
            let mut list = list.clone();
            list.add(entry.clone());
            let guard = WatchGuard {
                system_file_exclusions: Some(list),
                ..WatchGuard::default()
            };
            return Ok(ExclusionChange::Privileged(guard, entry));
        }
        Ok(ExclusionChange::Settings(
            current.with_exclusion(&self.kind, entry.clone()),
            entry,
        ))
    }

    pub fn label(&self) -> &str {
        &self.entry.label
    }

    pub(super) fn noun(&self) -> &'static str {
        self.kind
            .exclusion_subject()
            .map_or("entity", ExclusionSubject::noun)
    }

    /// The button text, with a long entity name cut short.
    pub fn button_label(&self) -> String {
        format!(
            "Exclude {} {}",
            self.noun(),
            truncate(self.label(), LABEL_MAX_CHARS)
        )
    }

    /// The button text once the entity is excluded.
    pub fn excluded_label(&self) -> String {
        let noun = self.noun();
        let mut chars = noun.chars();
        let first = chars.next().map(|c| c.to_ascii_uppercase());
        format!("{}{} excluded", first.unwrap_or_default(), chars.as_str())
    }

    fn tooltip(&self) -> String {
        format!(
            "Stop recording {} events about {} {}. Existing events stay. You can remove it on Event types.",
            event_kind_label(&self.kind),
            self.noun(),
            self.label()
        )
    }
}

/// A button beside a field value that opens an external site; nothing is sent until it is pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldAction {
    OpenRelease(String),
    LookupIp(String),
    LookupHost(String),
    Search(String),
}

impl FieldAction {
    /// The actions offered for a field; only a few keys have any.
    pub fn for_row(key: &str, value: &str) -> Vec<Self> {
        let value = value.trim().to_owned();
        match key {
            field::RELEASE_URL => vec![Self::OpenRelease(value)],
            field::REMOTE_IP => vec![Self::LookupIp(value)],
            field::REMOTE_HOST => vec![Self::LookupHost(value.clone()), Self::Search(value)],
            field::APP_NAME => vec![Self::Search(value)],
            _ => Vec::new(),
        }
    }

    /// The address to open, or why it must not be opened.
    pub fn url(&self, links: &UrlBuilder) -> Result<SafeUrl, String> {
        match self {
            Self::OpenRelease(url) => SafeUrl::parse(url, false)
                .map_err(|error| format!("The release page address was not opened: {error}")),
            Self::LookupIp(text) => {
                let ip = text
                    .parse::<IpAddr>()
                    .map_err(|_| format!("{text} is not an IP address that can be looked up"))?;
                links
                    .ip_lookup(ip)
                    .map(|link| link.url)
                    .map_err(|e| crate::copy::shell_action_failed(&e))
            }
            Self::LookupHost(host) => links
                .whois(host)
                .map(|link| link.url)
                .map_err(|e| crate::copy::shell_action_failed(&e)),
            Self::Search(text) => links
                .web_search(text)
                .map(|link| link.url)
                .map_err(|e| crate::copy::shell_action_failed(&e)),
        }
    }

    fn kind(&self) -> Option<LookupKind> {
        match self {
            Self::OpenRelease(_) => None,
            Self::LookupIp(_) => Some(LookupKind::Ip),
            Self::LookupHost(_) => Some(LookupKind::Host),
            Self::Search(_) => Some(LookupKind::Search),
        }
    }

    /// The button text; lookups name the site they open.
    pub fn label(&self, links: &UrlBuilder) -> String {
        let provider = self.kind().and_then(|kind| links.label(kind).ok());
        match (self, provider) {
            (Self::OpenRelease(_), _) => "Open".to_owned(),
            (Self::Search(_), _) => "Search the web".to_owned(),
            (_, Some(site)) => format!("Look up on {site}"),
            (_, None) => "Look up".to_owned(),
        }
    }

    pub fn tooltip(&self, links: &UrlBuilder) -> String {
        let site = self.kind().and_then(|kind| links.label(kind).ok());
        match (self, site) {
            (Self::OpenRelease(_), _) => {
                "Opens the release page in your browser. Nothing is sent until you click."
                    .to_owned()
            }
            (_, Some(site)) => format!(
                "Opens {site} in your browser with this value. Nothing is sent until you click."
            ),
            (_, None) => "The lookup site in Settings is not valid.".to_owned(),
        }
    }

    fn button<'a>(&self, links: &UrlBuilder, p: Palette) -> Element<'a, Message> {
        let button = focus_button(p, text(self.label(links)).size(12))
            .padding([3, 10])
            .style(p.button(ButtonKind::Ghost))
            .on_press(Message::FieldAction(self.clone()));
        Tooltip::new(button, self.tooltip(links)).view(p)
    }
}

/// Longest entity name shown on the button before it is cut with an ellipsis.
const LABEL_MAX_CHARS: usize = 32;

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}...", kept.trim_end())
}

/// The dialog layered over `base`.
pub fn view<'a>(
    base: Element<'a, Message>,
    record: &'a EventRecord,
    detail: &Detail,
    links: &UrlBuilder,
    p: Palette,
) -> Element<'a, Message> {
    let mut body = column![header(record, p)].spacing(12);
    body = body.push(
        text(&record.summary)
            .size(14)
            .color(p.text)
            .wrapping(text::Wrapping::WordOrGlyph),
    );
    if let Some(details) = record.details.as_deref().filter(|d| !d.trim().is_empty()) {
        body = body.push(
            Section::new(
                "Details",
                text(details.trim())
                    .size(13)
                    .color(p.text)
                    .wrapping(text::Wrapping::WordOrGlyph),
            )
            .view(p),
        );
    }
    let rows = fields::rows(record);
    if !rows.is_empty() {
        let actions: Vec<Vec<FieldAction>> = rows
            .iter()
            .map(|entry| FieldAction::for_row(&entry.key, &entry.value))
            .collect();
        let list = FieldList::new(rows.into_iter().map(|entry| (entry.label, entry.value)));
        let list = list.view_with(p, |index| {
            actions[index]
                .iter()
                .map(|action| action.button(links, p))
                .collect()
        });
        body = body.push(Section::new("Fields", list).view(p));
    }
    if let Some(path) = &record.path {
        let row = path_row(path, detail.path_available, detail.path_is_dir, p);
        body = body.push(Section::new("Location", row).view(p));
    }
    if detail.exclusion == ExclusionState::Unavailable && detail.target().is_some() {
        let reason = detail
            .unavailable_reason
            .as_deref()
            .unwrap_or("unknown reason");
        body = body.push(
            text(format!("Exclusions unavailable: {reason}"))
                .size(12)
                .color(p.text_muted),
        );
    }

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title(record.title.clone())
        .size(ModalSize::Standard)
        .footer(footer(record, detail, p))
        .view(p)
}

fn header<'a>(record: &'a EventRecord, p: Palette) -> Element<'a, Message> {
    let ms = u64::try_from(record.ts_unix_ms).unwrap_or(0);
    let when = Tooltip::new(
        text(format_absolute(ms)).size(12).color(p.text_muted),
        format_absolute_at(ms, UtcOffset::UTC),
    )
    .view(p);
    let read_state = if is_unread(record) { "Unread" } else { "Read" };
    let mut line = row![
        Badge::new(event_kind_label(&record.kind)).view(p),
        Badge::new(CriticalityLabels::name(record.criticality))
            .tone(criticality_tone(record.criticality))
            .view(p),
        when,
        text(read_state).size(12).color(p.text_muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    if record.criticality.tracks_read_state() {
        let label = if is_unread(record) {
            "Mark as read"
        } else {
            "Mark as unread"
        };
        line = line.push(small_button(
            p,
            label,
            ButtonKind::Ghost,
            Some(Message::ToggleRead(record.id)),
        ));
    }
    line.into()
}

fn path_row<'a>(path: &str, available: bool, is_dir: bool, p: Palette) -> Element<'a, Message> {
    let open_label = if is_dir {
        "Open folder"
    } else {
        "Show in file manager"
    };
    let open = focus_button(p, text(open_label).size(13))
        .padding([5, 12])
        .style(p.button(ButtonKind::Primary))
        .on_press_maybe(available.then_some(Message::OpenDirectory));
    let open: Element<'a, Message> = if available {
        open.into()
    } else {
        Tooltip::new(open, "The path no longer exists on this computer.").view(p)
    };
    let copy = focus_button(p, text("Copy path").size(13))
        .padding([5, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press(Message::CopyPath);
    column![
        field_row("Path", DisplayPath::normalise(path).into_owned(), p),
        row![space().width(LABEL_WIDTH + COLUMN_GAP), open, copy]
            .spacing(8)
            .align_y(Alignment::Center),
    ]
    .spacing(8)
    .into()
}

fn exclude_button<'a>(
    target: &ExclusionTarget,
    state: ExclusionState,
    p: Palette,
) -> Option<Element<'a, Message>> {
    let (label, press, tip) = match state {
        ExclusionState::Unknown | ExclusionState::Unavailable => return None,
        ExclusionState::Available => (
            target.button_label(),
            Some(Message::ExcludeEntity),
            target.tooltip(),
        ),
        ExclusionState::Saving => (
            target.button_label(),
            None,
            "Saving the exclusion.".to_owned(),
        ),
        ExclusionState::Excluded => (
            target.excluded_label(),
            None,
            format!(
                "{} {} is excluded. You can remove it on Event types.",
                target.noun(),
                target.label()
            ),
        ),
    };
    let button = focus_button(p, text(label).size(13))
        .padding([6, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press_maybe(press);
    Some(Tooltip::new(button, tip).view(p))
}

fn footer<'a>(record: &'a EventRecord, detail: &Detail, p: Palette) -> Element<'a, Message> {
    let mut actions = row![focus_button(p, text("Copy all").size(13))
        .padding([6, 12])
        .style(p.button(ButtonKind::Ghost))
        .on_press(Message::CopyAll)]
    .spacing(8)
    .align_y(Alignment::Center);
    actions = actions.push(space().width(Length::Fill));
    if let Some(button) = detail
        .target()
        .and_then(|target| exclude_button(&target, detail.exclusion, p))
    {
        actions = actions.push(button);
    }
    if let Some(target) = GoToTarget::for_record(record) {
        actions = actions.push(
            focus_button(p, text(target.label()).size(13))
                .padding([6, 12])
                .style(p.button(ButtonKind::Ghost))
                .on_press(Message::GoTo(target)),
        );
    }
    actions
        .push(
            focus_button(p, text("Close").size(13))
                .padding([6, 14])
                .style(p.button(ButtonKind::Primary))
                .on_press(Message::CloseDetail),
        )
        .into()
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::{field, Criticality, EventField, SourceRef};

    use super::*;

    fn throughput(fields: &[(&str, &str)]) -> EventRecord {
        EventRecord {
            id: 1,
            ts_unix_ms: 1_700_000_000_000,
            kind: EventKind::NetworkThroughput,
            criticality: Criticality::Event,
            title: "High network throughput".into(),
            summary: "Curl at 560.0 Mbps".into(),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: fields
                .iter()
                .map(|(key, value)| EventField::new(*key, *value))
                .collect(),
            path: None,
        }
    }

    fn label(fields: &[(&str, &str)]) -> Option<String> {
        ExclusionTarget::from_record(&throughput(fields)).map(|t| t.entry.label)
    }

    #[test]
    fn the_label_falls_back_from_name_to_file_name_to_id() {
        let named = [
            (field::APP_ID, "app-1"),
            (field::APP_NAME, "Curl"),
            (field::EXE_PATH, r"C:\tools\curl.exe"),
        ];
        assert_eq!(label(&named).as_deref(), Some("Curl"));
        assert_eq!(label(&named[..1]).as_deref(), Some("app-1"));
        let windows = [
            (field::APP_ID, "app-1"),
            (field::EXE_PATH, r"C:\tools\curl.exe"),
        ];
        assert_eq!(label(&windows).as_deref(), Some("curl.exe"));
        let unix = [(field::APP_ID, "app-1"), (field::EXE_PATH, "/usr/bin/curl")];
        assert_eq!(label(&unix).as_deref(), Some("curl"));
        let target = ExclusionTarget::from_record(&throughput(&unix)).unwrap();
        assert_eq!(target.entry.detail.as_deref(), Some("/usr/bin/curl"));
    }

    #[test]
    fn only_a_known_app_of_a_supporting_kind_is_a_target() {
        assert_eq!(label(&[]), None);
        assert_eq!(label(&[(field::APP_ID, "  ")]), None);
        let unknown = uplink_core::identity::UNKNOWN_PROCESS_ID;
        assert_eq!(label(&[(field::APP_ID, unknown)]), None);
        let mut record = throughput(&[(field::APP_ID, "app-1")]);
        record.kind = EventKind::InstallAdded;
        assert_eq!(ExclusionTarget::from_record(&record), None);
    }

    fn button_for(
        kind: EventKind,
        source_ref: Option<SourceRef>,
        fields: &[(&str, &str)],
    ) -> Option<String> {
        let mut record = throughput(fields);
        record.kind = kind;
        record.source_ref = source_ref;
        ExclusionTarget::from_record(&record).map(|t| t.button_label())
    }

    #[test]
    fn each_kind_names_its_entity_on_the_button() {
        let app = [(field::APP_ID, "a1"), (field::APP_NAME, "Curl")];
        assert_eq!(
            button_for(EventKind::NetworkThroughput, None, &app).as_deref(),
            Some("Exclude app Curl")
        );
        assert_eq!(
            button_for(EventKind::NetworkServiceFirstSeen, None, &app).as_deref(),
            Some("Exclude service Curl")
        );
        let package = Some(SourceRef::InstallPackage { key: "k".into() });
        assert_eq!(
            button_for(
                EventKind::InstallAdded,
                package,
                &[(field::PACKAGE_NAME, "Foo 1.2")]
            )
            .as_deref(),
            Some("Exclude package Foo 1.2")
        );
        let device = Some(SourceRef::Device {
            device_id: "d1".into(),
        });
        assert_eq!(
            button_for(
                EventKind::DeviceAdded,
                device,
                &[(field::DEVICE_NAME, "Logitech Mouse")]
            )
            .as_deref(),
            Some("Exclude device Logitech Mouse")
        );
        let target = Some(SourceRef::ReachabilityTarget {
            target_id: "t1".into(),
        });
        assert_eq!(
            button_for(
                EventKind::ReachabilityIncident,
                target,
                &[(field::TARGET, "gw")]
            )
            .as_deref(),
            Some("Exclude target gw")
        );
        let health = [
            (field::COMPONENT, "Network collector"),
            (field::SERVICE_STATUS, "degraded"),
        ];
        assert_eq!(
            button_for(EventKind::AgentServiceChanged, None, &health).as_deref(),
            Some("Exclude component Network collector")
        );
        let lifecycle = [(field::SERVICE_STATUS, "started")];
        assert_eq!(
            button_for(EventKind::AgentServiceChanged, None, &lifecycle),
            None
        );
        assert_eq!(
            button_for(EventKind::AgentUpdateAvailable, None, &app).as_deref(),
            Some("Exclude release arcane-uplink")
        );
        assert_eq!(
            button_for(EventKind::Other("x".into()), None, &app).as_deref(),
            Some("Exclude source x")
        );
        // A file change names its file; one without a path has nothing to exclude.
        assert_eq!(button_for(EventKind::SystemFileChanged, None, &app), None);
        assert_eq!(
            button_for(
                EventKind::SystemFileChanged,
                None,
                &[(field::FILE_PATH, "/etc/hosts")]
            )
            .as_deref(),
            Some("Exclude path hosts")
        );
    }

    fn file_record(path: &str) -> EventRecord {
        let mut record = throughput(&[]);
        record.kind = EventKind::SystemFileChanged;
        record.path = Some(path.into());
        record
    }

    #[test]
    fn a_system_file_exclusion_is_planned_as_a_privileged_change_with_the_stored_list() {
        let target = ExclusionTarget::from_record(&file_record("/etc/hosts")).unwrap();
        let other = EntityExclusion::new("pattern:other", "other", None).with_pattern("^/etc/x$");
        let current = EventSettings::default().with_exclusion(&EventKind::SystemFileChanged, other);
        let pattern = target.default_pattern().unwrap();
        let Ok(ExclusionChange::Privileged(guard, entry)) = target.plan(&current, Some(pattern))
        else {
            panic!("expected SetWatchPaths");
        };
        assert_eq!(entry.pattern.as_deref(), Some(pattern));
        assert_eq!(entry.key, ExclusionList::pattern_key(pattern));
        let list = guard.system_file_exclusions.expect("the list");
        assert_eq!(list.len(), 2);
        assert!(list.contains("pattern:other") && list.contains(&entry.key));
        assert_eq!(guard.system_files, None);
        assert_eq!(guard.excluded_mode, None);
    }

    #[test]
    fn another_kind_is_planned_as_a_settings_change_keyed_by_its_entity() {
        let record = throughput(&[(field::APP_ID, "app-1"), (field::EXE_PATH, "/usr/bin/curl")]);
        let target = ExclusionTarget::from_record(&record).unwrap();
        let Ok(ExclusionChange::Settings(settings, entry)) =
            target.plan(&EventSettings::default(), Some("^/usr/bin/curl$"))
        else {
            panic!("expected SetSettings");
        };
        assert_eq!(entry.key, "app-1");
        assert_eq!(entry.pattern.as_deref(), Some("^/usr/bin/curl$"));
        assert!(settings.is_excluded(&EventKind::NetworkThroughput, "app-1"));
        let Ok(ExclusionChange::Settings(_, plain)) = target.plan(&EventSettings::default(), None)
        else {
            panic!("expected SetSettings");
        };
        assert_eq!(plain, target.entry);
    }

    #[test]
    fn a_pattern_that_cannot_be_stored_is_refused_before_any_request() {
        let target = ExclusionTarget::from_record(&file_record("/etc/hosts")).unwrap();
        let current = EventSettings::default();
        assert!(target.plan(&current, Some("(")).is_err());
        assert!(target.plan(&current, Some("")).is_err());
        assert!(target.plan(&current, Some(&"a".repeat(513))).is_err());
        let taken = target.plan(&current, target.default_pattern());
        let Ok(ExclusionChange::Privileged(guard, _)) = taken else {
            panic!("expected SetWatchPaths");
        };
        let stored = EventSettings {
            exclusions: [(
                EventKind::SystemFileChanged,
                guard.system_file_exclusions.unwrap(),
            )]
            .into(),
            ..EventSettings::default()
        };
        assert!(target.plan(&stored, target.default_pattern()).is_err());
    }

    #[test]
    fn a_pattern_covering_the_record_counts_as_excluded() {
        let target = ExclusionTarget::from_record(&file_record("/etc/hosts")).unwrap();
        assert!(!target.is_excluded_by(&EventSettings::default()));
        let covering = EntityExclusion::new("pattern:a", "a", None).with_pattern("^/etc/");
        let settings = EventSettings::default().with_exclusion(&target.kind, covering);
        assert!(target.is_excluded_by(&settings));
        let elsewhere = EntityExclusion::new("pattern:b", "b", None).with_pattern("^/var/");
        let settings = EventSettings::default().with_exclusion(&target.kind, elsewhere);
        assert!(!target.is_excluded_by(&settings));
    }

    #[test]
    fn a_long_name_is_cut_on_the_button_but_whole_in_the_tooltip() {
        let long = "n".repeat(60);
        let record = throughput(&[(field::APP_ID, "a1"), (field::APP_NAME, &long)]);
        let target = ExclusionTarget::from_record(&record).unwrap();
        let button = target.button_label();
        assert!(button.ends_with("..."));
        assert!(button.chars().count() < "Exclude app ".len() + 40);
        assert!(target.tooltip().contains(&long));
        assert_eq!(target.excluded_label(), "App excluded");
    }

    fn default_links() -> UrlBuilder {
        UrlBuilder::new(&uplink_core::LookupProviders::default())
    }

    #[test]
    fn only_the_listed_keys_offer_actions() {
        assert_eq!(
            FieldAction::for_row(field::RELEASE_URL, "https://a.org/r"),
            [FieldAction::OpenRelease("https://a.org/r".into())]
        );
        assert_eq!(
            FieldAction::for_row(field::REMOTE_IP, "203.0.113.7").len(),
            1
        );
        assert_eq!(
            FieldAction::for_row(field::REMOTE_HOST, "a.example").len(),
            2
        );
        for key in [
            field::PUBLISHER,
            field::ASN,
            field::EXE_PATH,
            field::COUNTRY,
        ] {
            assert!(FieldAction::for_row(key, "x").is_empty(), "{key}");
        }
    }

    #[test]
    fn a_release_page_must_be_https() {
        let links = default_links();
        let open = |url: &str| FieldAction::OpenRelease(url.into()).url(&links);
        assert_eq!(open("https://a.org/r").unwrap().as_str(), "https://a.org/r");
        for bad in [
            "http://a.org/r",
            "file:///c:/x",
            "javascript:alert(1)",
            "https://a b",
        ] {
            assert!(open(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lookups_use_the_configured_provider() {
        let defaults = default_links();
        let ip = FieldAction::LookupIp("203.0.113.7".into());
        assert_eq!(
            ip.url(&defaults).unwrap().as_str(),
            "https://ipinfo.io/203.0.113.7"
        );
        assert_eq!(ip.label(&defaults), "Look up on ipinfo.io");
        assert!(FieldAction::LookupIp("not-an-ip".into())
            .url(&defaults)
            .is_err());

        let custom = UrlBuilder::new(&uplink_core::LookupProviders {
            ip: uplink_core::ProviderChoice::Custom {
                template: "https://who.example/ip/{query}".into(),
            },
            ..Default::default()
        });
        assert_eq!(
            ip.url(&custom).unwrap().as_str(),
            "https://who.example/ip/203.0.113.7"
        );
        assert_eq!(ip.label(&custom), "Look up on who.example");
        let host = FieldAction::LookupHost("a b&c.example".into());
        assert!(host
            .url(&defaults)
            .unwrap()
            .as_str()
            .starts_with("https://www.whois.com/"));
        assert!(FieldAction::Search("  ".into()).url(&defaults).is_err());
    }

    #[test]
    fn the_dialog_builds_with_every_exclusion_state() {
        let record = throughput(&[(field::APP_ID, "app-1"), (field::APP_NAME, "Curl")]);
        let other = throughput(&[]);
        for state in [
            ExclusionState::Unknown,
            ExclusionState::Available,
            ExclusionState::Excluded,
            ExclusionState::Saving,
            ExclusionState::Unavailable,
        ] {
            let mut detail = Detail::new(record.clone());
            detail.exclusion = state;
            let p = crate::theme::Palette::default();
            let links = UrlBuilder::new(&uplink_core::LookupProviders::default());
            let _ = view(iced::widget::space().into(), &record, &detail, &links, p);
            let shown = exclude_button(&detail.target().unwrap(), state, p).is_some();
            assert_eq!(
                shown,
                !matches!(state, ExclusionState::Unknown | ExclusionState::Unavailable)
            );
        }
        assert!(Detail::new(other).target().is_none());
    }
}
