//! What a right-click menu on an entity (file, process, app, address, host) offers.
//!
//! The model ([`EntityRef`], [`EntityAction`]) and the builder live at shell level because menu
//! items map to shell messages. Pages describe the row with an [`EntityRef`] and what they know
//! in an [`EntityMenuContext`]; [`EntityMenuBuilder`] produces the grouped menu.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use iced::widget::Id;
use uplink_proto::actions::ProcessStart;

use super::app::Message;
use crate::features::reachability::{self, EventKey};
use crate::features::FeatureMessage;
use uplink_proto::reachability::ReportFormat;
use crate::kit::context_area::ContextTrigger;
use crate::kit::context_menu::{ContextMenu, MenuEntry, MenuItem};
use crate::kit::icon::Icon;

/// The thing a menu was opened on.
#[derive(Debug, Clone, PartialEq)]
pub enum EntityRef {
    File(PathBuf),
    Folder(PathBuf),
    Process {
        pid: u32,
        start: ProcessStart,
        image: String,
        path: Option<PathBuf>,
    },
    Service {
        name: String,
        display: String,
        path: Option<PathBuf>,
    },
    App {
        /// Stable application id (`AppIdentity::id`).
        id: String,
        name: String,
        path: Option<PathBuf>,
    },
    /// A Software inventory record.
    Package {
        key: String,
        name: String,
    },
    Ip(IpAddr),
    Host(String),
    /// One hop of a reachability path.
    Hop {
        ttl: u8,
        address: Option<IpAddr>,
        host: Option<String>,
    },
    /// One incident of the Reachability log.
    Incident {
        link: EventKey,
        /// Name of the target the incident is about.
        target: String,
        summary: String,
    },
}

impl EntityRef {
    /// First line of the menu header.
    pub fn title(&self) -> String {
        match self {
            Self::File(path) | Self::Folder(path) => path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into(),
            ),
            Self::Process { image, .. } => image.clone(),
            Self::Service { display, name, .. } => {
                let shown = if display.is_empty() { name } else { display };
                shown.clone()
            }
            Self::App { name, .. } | Self::Package { name, .. } => name.clone(),
            Self::Ip(ip) => ip.to_string(),
            Self::Host(host) => host.clone(),
            Self::Hop { ttl, .. } => format!("Hop {ttl}"),
            Self::Incident { link, .. } => crate::copy::reachability_event_label(link.kind).to_owned(),
        }
    }

    /// Second line of the menu header: the path or the most useful detail.
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::Process { pid, path, .. } => Some(
                path.as_ref()
                    .map_or_else(|| format!("Process {pid}"), |p| Self::shown(p)),
            ),
            Self::File(path) | Self::Folder(path) => Some(Self::shown(path)),
            Self::Service { path, name, .. } => Some(
                path.as_ref()
                    .map_or_else(|| name.clone(), |p| Self::shown(p)),
            ),
            Self::App { path, .. } => path.as_ref().map(|p| Self::shown(p)),
            Self::Incident { target, .. } => Some(target.clone()),
            Self::Hop { address, host, .. } => match (host, address) {
                (Some(host), Some(address)) => Some(format!("{host} - {address}")),
                (Some(only), None) => Some(only.clone()),
                (None, Some(address)) => Some(address.to_string()),
                (None, None) => None,
            },
            Self::Package { .. } | Self::Ip(_) | Self::Host(_) => None,
        }
    }

    /// The local path behind the entity, when it has one.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File(path) | Self::Folder(path) => Some(path),
            Self::Process { path, .. } | Self::Service { path, .. } | Self::App { path, .. } => {
                path.as_deref()
            }
            Self::Package { .. }
            | Self::Ip(_)
            | Self::Host(_)
            | Self::Hop { .. }
            | Self::Incident { .. } => None,
        }
    }

    /// The text copied by "Copy path" or "Copy name", and what it is called.
    fn copy_target(&self) -> (String, &'static str) {
        match self.path() {
            Some(path) => (Self::shown(path), "path"),
            None => match self {
                Self::Ip(ip) => (ip.to_string(), "address"),
                Self::Host(host) => (host.clone(), "host name"),
                Self::Hop {
                    address: Some(address),
                    ..
                } => (address.to_string(), "address"),
                Self::Incident { summary, .. } => (summary.clone(), "summary"),
                _ => (self.title(), "name"),
            },
        }
    }

    fn shown(path: &Path) -> String {
        uplink_core::DisplayPath::normalise(&path.to_string_lossy()).into_owned()
    }

    /// Text used for a web search about the entity; `None` for addresses, which have lookups.
    fn search_text(&self) -> Option<String> {
        match self {
            Self::Ip(_) => None,
            Self::Hop { address, .. } => address.map(|a| a.to_string()),
            Self::Incident { .. } => None,
            other => Some(other.title()).filter(|t| !t.trim().is_empty()),
        }
    }
}

/// Actions a menu can trigger. Phases that add menu entries add their variants here.
#[derive(Debug, Clone, PartialEq)]
pub enum EntityAction {
    RevealInFolder(PathBuf),
    OpenFolder(PathBuf),
    CopyText {
        text: String,
        label: &'static str,
    },
    IpLookup(IpAddr),
    HostLookup(String),
    WebSearch(String),
    ViewTimeline(EntityRef),
    ViewHistory(EntityRef),
    /// Opens the details of the entity on the screen that owns it.
    OpenDetails(EntityRef),
    OpenEventViewer {
        channel: String,
        record_id: u64,
    },
    /// Needs the agent and administrator approval; handled by the privileged action flow.
    Privileged(PrivilegedAction),
}

/// A change that needs the Arcane Uplink service or an administrator prompt, with the entity it
/// applies to.
#[derive(Debug, Clone, PartialEq)]
pub enum PrivilegedAction {
    KillProcess(EntityRef),
    StopService(EntityRef),
    RestartService(EntityRef),
    DeletePath(EntityRef),
}

impl PrivilegedAction {
    pub fn entity(&self) -> &EntityRef {
        match self {
            Self::KillProcess(entity)
            | Self::StopService(entity)
            | Self::RestartService(entity)
            | Self::DeletePath(entity) => entity,
        }
    }
}

/// A request from a page to open the menu of `entity`.
#[derive(Debug, Clone)]
pub struct EntityMenuRequest {
    /// `None` when the page supplies `prebuilt`.
    pub entity: Option<EntityRef>,
    pub trigger: ContextTrigger,
    /// Control that takes keyboard focus back when the menu is dismissed.
    pub restore_focus: Option<Id>,
    /// A menu the page built itself, shown as is instead of the one derived from `entity`.
    pub prebuilt: Option<ContextMenu<Message>>,
}

impl EntityMenuRequest {
    pub fn new(entity: EntityRef, trigger: ContextTrigger) -> Self {
        Self {
            entity: Some(entity),
            trigger,
            restore_focus: None,
            prebuilt: None,
        }
    }

    /// Shows `menu` as built by the page, for rows that are not a file, process or address.
    pub fn custom(menu: ContextMenu<Message>, trigger: ContextTrigger) -> Self {
        Self {
            prebuilt: Some(menu),
            entity: None,
            trigger,
            restore_focus: None,
        }
    }

    pub fn restore_focus(mut self, id: Id) -> Self {
        self.restore_focus = Some(id);
        self
    }
}

fn reachability_message(message: reachability::Message) -> Message {
    Message::Feature(Box::new(FeatureMessage::Reachability(message)))
}

/// A disabled menu item always says why.
pub struct Disabled(&'static str);

impl Disabled {
    pub fn because(reason: &'static str) -> Self {
        Self(reason)
    }

    pub fn apply<A>(self, item: MenuItem<A>) -> MenuItem<A> {
        item.enabled(false).hint(self.0)
    }
}

/// Provider names for the web group; `None` when the stored template is not valid.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LookupLabels {
    pub ip: Option<String>,
    pub host: Option<String>,
    pub search: Option<String>,
}

impl LookupLabels {
    pub fn from_builder(builder: &uplink_host::shell_actions::UrlBuilder) -> Self {
        use uplink_core::LookupKind;
        Self {
            ip: builder.label(LookupKind::Ip).ok(),
            host: builder.label(LookupKind::Host).ok(),
            search: builder.label(LookupKind::Search).ok(),
        }
    }
}

/// What the page knows about the entity beyond the row itself.
#[derive(Debug, Clone, Default)]
pub struct EntityMenuContext {
    /// Result of the existence check of the entity's path; `None` when not checked.
    pub path_exists: Option<bool>,
    pub labels: LookupLabels,
    /// Why the timeline or history is not available, when it is not.
    pub timeline_unavailable: Option<&'static str>,
    pub history_unavailable: Option<&'static str>,
    /// Offer the actions that need administrator approval.
    pub privileged: bool,
    /// Cap on the menu height; taller menus scroll.
    pub max_height: Option<f32>,
}

const SETTINGS_INVALID: &str = "The lookup address in Settings is not valid";

pub struct EntityMenuBuilder {
    entity: EntityRef,
    groups: Vec<Vec<MenuEntry<Message>>>,
    extras: Vec<MenuEntry<Message>>,
    privileged: Vec<MenuEntry<Message>>,
    max_height: Option<f32>,
}

impl EntityMenuBuilder {
    pub fn for_entity(entity: &EntityRef, context: &EntityMenuContext) -> Self {
        let groups = vec![
            Self::navigate_group(entity, context),
            Self::file_group(entity, context),
            Self::web_group(entity, context),
        ];
        Self {
            entity: entity.clone(),
            groups,
            extras: Vec::new(),
            privileged: Self::privileged_group(entity, context),
            max_height: context.max_height,
        }
    }

    /// Adds an entry the page knows about; extras form their own group before the privileged one.
    pub fn extra(mut self, entry: MenuEntry<Message>) -> Self {
        self.extras.push(entry);
        self
    }

    pub fn build(self) -> ContextMenu<Message> {
        let mut menu = ContextMenu::new().header(self.header());
        let groups = self
            .groups
            .into_iter()
            .chain([self.extras, self.privileged])
            .filter(|group| !group.is_empty());
        for (index, group) in groups.enumerate() {
            if index > 0 {
                menu.push(MenuEntry::Separator);
            }
            for entry in group {
                menu.push(entry);
            }
        }
        let menu = menu.fit_width();
        match self.max_height {
            Some(max) => menu.max_height(max),
            None => menu,
        }
    }

    fn header(&self) -> String {
        match self.entity.detail() {
            Some(detail) => format!("{}\n{detail}", self.entity.title()),
            None => self.entity.title(),
        }
    }

    fn item(label: impl Into<String>, action: EntityAction) -> MenuItem<Message> {
        MenuItem::new(label, Message::EntityAction(action))
    }

    fn navigate_group(entity: &EntityRef, cx: &EntityMenuContext) -> Vec<MenuEntry<Message>> {
        let mut group = Vec::new();
        if matches!(entity, EntityRef::Hop { .. }) {
            group.push(MenuEntry::Item(
                Self::item("Hop details", EntityAction::OpenDetails(entity.clone()))
                    .icon(Icon::Info),
            ));
        }
        if let EntityRef::Incident { link, .. } = entity {
            group.push(MenuEntry::Item(
                MenuItem::new(
                    "Open details",
                    reachability_message(reachability::Message::OpenIncident(link.clone())),
                )
                .icon(Icon::Info),
            ));
            group.push(MenuEntry::Item(
                MenuItem::new(
                    "Go to target path",
                    reachability_message(reachability::Message::ShowTargetPath(
                        link.target_id.clone(),
                    )),
                )
                .icon(Icon::Radar),
            ));
        }
        if matches!(entity, EntityRef::Package { .. } | EntityRef::App { .. }) {
            let item = Self::item("View timeline", EntityAction::ViewTimeline(entity.clone()))
                .icon(Icon::History);
            group.push(MenuEntry::Item(match cx.timeline_unavailable {
                Some(reason) => Disabled::because(reason).apply(item),
                None => item,
            }));
        }
        if matches!(
            entity,
            EntityRef::App { .. }
                | EntityRef::Process { .. }
                | EntityRef::Ip(_)
                | EntityRef::Host(_)
                | EntityRef::Hop { .. }
        ) {
            let item = Self::item("View history", EntityAction::ViewHistory(entity.clone()))
                .icon(Icon::History);
            group.push(MenuEntry::Item(match cx.history_unavailable {
                Some(reason) => Disabled::because(reason).apply(item),
                None => item,
            }));
        }
        group
    }

    fn file_group(entity: &EntityRef, cx: &EntityMenuContext) -> Vec<MenuEntry<Message>> {
        let mut group = Vec::new();
        let has_path_kind = !matches!(
            entity,
            EntityRef::Package { .. }
                | EntityRef::Ip(_)
                | EntityRef::Host(_)
                | EntityRef::Hop { .. }
                | EntityRef::Incident { .. }
        );
        if has_path_kind {
            let folder = matches!(entity, EntityRef::Folder(_));
            let label = if folder {
                "Open folder"
            } else {
                "Show in folder"
            };
            let item = match entity.path() {
                Some(path) => {
                    let action = if folder {
                        EntityAction::OpenFolder(path.to_path_buf())
                    } else {
                        EntityAction::RevealInFolder(path.to_path_buf())
                    };
                    let item = Self::item(label, action).icon(Icon::FileText);
                    if cx.path_exists == Some(false) {
                        Disabled::because("The path no longer exists").apply(item)
                    } else {
                        item
                    }
                }
                None => Disabled::because("No path is known").apply(
                    Self::item(label, EntityAction::OpenFolder(PathBuf::new()))
                        .icon(Icon::FileText),
                ),
            };
            group.push(MenuEntry::Item(item));
        }
        let nothing_to_copy = matches!(entity, EntityRef::Hop { address: None, .. });
        let (text, label) = entity.copy_target();
        if !nothing_to_copy {
            group.push(MenuEntry::Item(
                Self::item(
                    format!("Copy {label}"),
                    EntityAction::CopyText { text, label },
                )
                .icon(Icon::Copy),
            ));
        }
        if let EntityRef::Incident { link, .. } = entity {
            for format in [ReportFormat::Html, ReportFormat::Pdf] {
                let label = match format {
                    ReportFormat::Html => "Save HTML report",
                    ReportFormat::Pdf => "Save PDF report",
                };
                group.push(MenuEntry::Item(
                    MenuItem::new(
                        label,
                        reachability_message(reachability::Message::SaveReport(
                            link.clone(),
                            format,
                        )),
                    )
                    .icon(Icon::Download),
                ));
            }
        }
        if let EntityRef::Hop {
            host: Some(host), ..
        } = entity
        {
            group.push(MenuEntry::Item(
                Self::item(
                    "Copy host name",
                    EntityAction::CopyText {
                        text: host.clone(),
                        label: "host name",
                    },
                )
                .icon(Icon::Copy),
            ));
        }
        group
    }

    fn web_group(entity: &EntityRef, cx: &EntityMenuContext) -> Vec<MenuEntry<Message>> {
        let mut group = Vec::new();
        let lookup = |label: &Option<String>, subject: String, action: EntityAction| {
            Some(match label {
                Some(label) => Self::item(format!("Look up {subject} on {label}"), action),
                None => Disabled::because(SETTINGS_INVALID)
                    .apply(Self::item(format!("Look up {subject}"), action)),
            })
        };
        let lookup_item = match entity {
            EntityRef::Ip(ip)
            | EntityRef::Hop {
                address: Some(ip), ..
            } => lookup(&cx.labels.ip, ip.to_string(), EntityAction::IpLookup(*ip)),
            EntityRef::Host(host) => lookup(
                &cx.labels.host,
                host.clone(),
                EntityAction::HostLookup(host.clone()),
            ),
            _ => None,
        };
        group.extend(lookup_item.map(MenuEntry::Item));
        if let Some(text) = entity.search_text() {
            let item = match &cx.labels.search {
                Some(label) => Self::item(
                    format!("Search the web on {label}"),
                    EntityAction::WebSearch(text),
                ),
                None => Disabled::because(SETTINGS_INVALID)
                    .apply(Self::item("Search the web", EntityAction::WebSearch(text))),
            };
            group.push(MenuEntry::Item(item));
        }
        group
    }

    fn privileged_group(entity: &EntityRef, cx: &EntityMenuContext) -> Vec<MenuEntry<Message>> {
        if !cx.privileged {
            return Vec::new();
        }
        let action = match entity {
            EntityRef::Process { .. } => Some((
                "End process",
                PrivilegedAction::KillProcess(entity.clone()),
            )),
            EntityRef::Service { .. } => Some((
                "Stop service",
                PrivilegedAction::StopService(entity.clone()),
            )),
            EntityRef::File(_) => Some((
                "Delete file",
                PrivilegedAction::DeletePath(entity.clone()),
            )),
            _ => None,
        };
        action
            .into_iter()
            .map(|(label, action)| {
                MenuEntry::Item(
                    Self::item(label, EntityAction::Privileged(action))
                        .icon(Icon::Trash)
                        .hint("Needs administrator approval")
                        .danger(true),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> EntityMenuContext {
        EntityMenuContext {
            labels: LookupLabels {
                ip: Some("ipinfo.io".into()),
                host: Some("whois.com".into()),
                search: Some("DuckDuckGo".into()),
            },
            privileged: true,
            ..EntityMenuContext::default()
        }
    }

    fn entities() -> Vec<EntityRef> {
        vec![
            EntityRef::File(PathBuf::from("/opt/app/x.exe")),
            EntityRef::Folder(PathBuf::from("/opt/app")),
            EntityRef::Process {
                pid: 7,
                start: ProcessStart::EpochSeconds(1),
                image: "x.exe".into(),
                path: Some(PathBuf::from("/opt/app/x.exe")),
            },
            EntityRef::Service {
                name: "svc".into(),
                display: "Service".into(),
                path: None,
            },
            EntityRef::App {
                id: "a1".into(),
                name: "App".into(),
                path: Some(PathBuf::from("/opt/app/x")),
            },
            EntityRef::Package {
                key: "k".into(),
                name: "Package".into(),
            },
            EntityRef::Ip("203.0.113.7".parse().unwrap()),
            EntityRef::Host("example.com".into()),
            EntityRef::Hop {
                ttl: 3,
                address: Some("203.0.113.9".parse().unwrap()),
                host: Some("edge.example.net".into()),
            },
            EntityRef::Hop {
                ttl: 4,
                address: None,
                host: None,
            },
            EntityRef::Incident {
                link: EventKey {
                    kind: uplink_proto::reachability::ReachabilityEventKind::EndpointDown,
                    target_id: "t1".into(),
                    ts_unix_ms: 1_000,
                },
                target: "Gateway".into(),
                summary: "Gateway went down".into(),
            },
        ]
    }

    fn shape(menu: &ContextMenu<Message>) -> Vec<&'static str> {
        menu.entries()
            .iter()
            .map(|entry| match entry {
                MenuEntry::Header(_) => "header",
                MenuEntry::Separator => "sep",
                MenuEntry::Item(item) if item.danger => "danger",
                MenuEntry::Item(_) => "item",
            })
            .collect()
    }

    #[test]
    fn separators_are_never_leading_trailing_or_doubled() {
        for entity in entities() {
            let menu = EntityMenuBuilder::for_entity(&entity, &context()).build();
            let shape = shape(&menu);
            assert_eq!(shape[0], "header", "{entity:?}");
            assert_ne!(shape[1], "sep", "{entity:?}");
            assert_ne!(*shape.last().unwrap(), "sep", "{entity:?}");
            assert!(!shape.windows(2).any(|w| w == ["sep", "sep"]), "{entity:?}");
        }
    }

    #[test]
    fn danger_items_come_last_and_carry_the_approval_hint() {
        let menu = EntityMenuBuilder::for_entity(&entities()[2], &context()).build();
        let items: Vec<_> = menu
            .entries()
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item(item) => Some(item),
                _ => None,
            })
            .collect();
        let last = items.last().unwrap();
        assert!(last.danger && last.enabled);
        assert_eq!(last.hint.as_deref(), Some("Needs administrator approval"));
        assert!(items[..items.len() - 1].iter().all(|i| !i.danger));
    }

    #[test]
    fn every_disabled_item_states_a_reason() {
        let mut cx = context();
        cx.path_exists = Some(false);
        cx.timeline_unavailable = Some("No timeline yet");
        cx.history_unavailable = Some("No history yet");
        cx.labels = LookupLabels::default();
        let mut disabled = 0;
        for entity in entities() {
            let menu = EntityMenuBuilder::for_entity(&entity, &cx).build();
            for entry in menu.entries() {
                if let MenuEntry::Item(item) = entry {
                    if !item.enabled {
                        disabled += 1;
                        assert!(item.hint.is_some(), "{} on {entity:?}", item.label);
                    }
                }
            }
        }
        assert!(disabled > 5);
    }

    #[test]
    fn a_missing_path_disables_show_in_folder_with_a_reason() {
        let service = &entities()[3];
        let menu = EntityMenuBuilder::for_entity(service, &context()).build();
        let reveal = menu
            .entries()
            .iter()
            .find_map(|e| match e {
                MenuEntry::Item(item) if item.label == "Show in folder" => Some(item),
                _ => None,
            })
            .unwrap();
        assert!(!reveal.enabled);
        assert_eq!(reveal.hint.as_deref(), Some("No path is known"));
    }

    #[test]
    fn lookups_name_the_provider() {
        let menu = EntityMenuBuilder::for_entity(&entities()[6], &context()).build();
        let labels: Vec<_> = menu
            .entries()
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item(item) => Some(item.label.clone()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"Look up 203.0.113.7 on ipinfo.io".to_owned()));
        assert!(!labels.iter().any(|l| l.starts_with("Search the web")));
    }

    #[test]
    fn a_hop_menu_offers_details_history_copies_and_lookups() {
        let labels = |entity: &EntityRef| -> Vec<String> {
            EntityMenuBuilder::for_entity(entity, &context())
                .build()
                .entries()
                .iter()
                .filter_map(|e| match e {
                    MenuEntry::Item(item) => Some(item.label.clone()),
                    _ => None,
                })
                .collect()
        };
        let entities = entities();
        assert_eq!(
            labels(&entities[8]),
            [
                "Hop details",
                "View history",
                "Copy address",
                "Copy host name",
                "Look up 203.0.113.9 on ipinfo.io",
                "Search the web on DuckDuckGo",
            ]
        );
        assert_eq!(labels(&entities[9]), ["Hop details", "View history"]);
        assert_eq!(
            labels(&entities[10]),
            [
                "Open details",
                "Go to target path",
                "Copy summary",
                "Save HTML report",
                "Save PDF report",
            ]
        );
    }

    #[test]
    fn extras_sit_between_the_web_and_privileged_groups() {
        let extra = MenuEntry::Item(MenuItem::new("Extra", Message::ShowMain));
        let menu = EntityMenuBuilder::for_entity(&entities()[2], &context())
            .extra(extra)
            .build();
        let labels: Vec<_> = menu
            .entries()
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item(item) => Some(item.label.as_str()),
                _ => None,
            })
            .collect();
        let extra_at = labels.iter().position(|l| *l == "Extra").unwrap();
        assert_eq!(extra_at, labels.len() - 2);
    }

    #[test]
    fn the_disabled_helper_sets_the_reason_line() {
        let item = Disabled::because("Because").apply(MenuItem::new("X", ()));
        assert!(!item.enabled);
        assert_eq!(item.hint.as_deref(), Some("Because"));
    }

    #[test]
    fn headers_show_normalised_paths() {
        let entity = EntityRef::File(PathBuf::from(r"\\?\C:\Tools\x.exe"));
        assert_eq!(entity.detail().as_deref(), Some(r"C:\Tools\x.exe"));
    }
}
