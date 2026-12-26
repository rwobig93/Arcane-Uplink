//! What the right-click menus of the Software pages offer, as plain data.
//!
//! One builder per record type returns the entries; the page turns them into a popup. What
//! differs between machines comes in through [`MenuFacts`], so every menu is testable without
//! a window and without the OS it would run on.

use std::collections::HashMap;

use uplink_host::shell_actions::Reveal;
use uplink_proto::installs::{
    InstallEvent, PackageRecord, PackageSourceKind, ReliabilityEvent, ReliabilityKind,
};

use super::likely_cause::LikelyCause;
use super::reliability_actions::{display_path, ReliabilityActions};
use super::reliability_lookup::{coredumpctl_command, is_journal_record, journalctl_command};
use crate::kit::context_menu::{MenuEntry, MenuItem};
use crate::kit::icon::Icon;
use crate::platform::uninstall::{UninstallEntry, UninstallEnv};
use crate::shell::entity_menu::{EntityAction, EntityRef, PrivilegedAction};

const APPROVAL_HINT: &str = "Needs administrator approval";
const SEARCH_SETTINGS_INVALID: &str = "The lookup address in Settings is not valid";
const NO_FOLDER: &str = "No install location is known";
const NETWORK_FOLDER: &str = "The install location is on the network";
const PATH_GONE: &str = "The path no longer exists";

/// What the Software page itself does for a chosen item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageAction {
    Details,
    ShowInTimeline {
        key: String,
        at_unix_ms: Option<i64>,
    },
    Uninstall,
}

/// What choosing an item does: something only this page can do, or a shell action.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    Page(PageAction),
    Shell(EntityAction),
}

pub type Entry = MenuEntry<MenuAction>;

/// Machine facts the menus depend on.
pub struct MenuFacts<'a> {
    pub env: &'a dyn UninstallEnv,
    /// Whether each path the menu offers to open exists, keyed by display path. A path that is
    /// not in the map has not been checked and counts as present.
    pub paths: HashMap<String, bool>,
    /// Key of the inventory package the record's application belongs to.
    pub app_package: Option<String>,
    /// Name of the web search provider, `None` when the Settings address is not valid.
    pub search_provider: Option<String>,
    /// Offer the actions that need the service or an administrator prompt.
    pub privileged: bool,
}

impl MenuFacts<'_> {
    fn path_gone(&self, path: &str) -> bool {
        self.paths.get(path) == Some(&false)
    }
}

/// Entries grouped by purpose; groups are separated and empty ones leave no separator.
#[derive(Default)]
struct Groups(Vec<Vec<Entry>>);

impl Groups {
    fn group(mut self, items: impl IntoIterator<Item = MenuItem<MenuAction>>) -> Self {
        self.0
            .push(items.into_iter().map(MenuEntry::Item).collect());
        self
    }

    fn finish(self) -> Vec<Entry> {
        let mut entries = Vec::new();
        for group in self.0.into_iter().filter(|group| !group.is_empty()) {
            if !entries.is_empty() {
                entries.push(MenuEntry::Separator);
            }
            entries.extend(group);
        }
        entries
    }
}

fn page(label: &str, action: PageAction) -> MenuItem<MenuAction> {
    MenuItem::new(label, MenuAction::Page(action))
}

fn shell(label: &str, action: EntityAction) -> MenuItem<MenuAction> {
    MenuItem::new(label, MenuAction::Shell(action))
}

fn copy(label: &str, text: String, noun: &'static str) -> MenuItem<MenuAction> {
    shell(label, EntityAction::CopyText { text, label: noun }).icon(Icon::Copy)
}

fn disabled(item: MenuItem<MenuAction>, reason: &str) -> MenuItem<MenuAction> {
    item.enabled(false).hint(reason)
}

fn search_item(query: String, facts: &MenuFacts<'_>) -> MenuItem<MenuAction> {
    let action = EntityAction::WebSearch(query);
    match &facts.search_provider {
        Some(provider) => shell(&format!("Search the web on {provider}"), action),
        None => disabled(shell("Search the web", action), SEARCH_SETTINGS_INVALID),
    }
}

/// The menu of an inventory row, and the package part of an install event row.
pub struct PackageMenu;

impl PackageMenu {
    /// Folder that holds the package: its install location, else the folder of the program the
    /// uninstall command starts.
    pub fn install_folder(record: &PackageRecord, env: &dyn UninstallEnv) -> Option<String> {
        if let Some(location) = record
            .install_location
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            // Checking or opening a share would sign in to whatever server the record names.
            return (!Reveal::is_network(location)).then(|| display_path(location));
        }
        match UninstallEntry::for_record_in(record, env) {
            UninstallEntry::Run(command) => {
                let program = display_path(&command.program);
                program
                    .rfind(['\\', '/'])
                    .filter(|&at| at > 0)
                    .map(|at| program[..at].to_owned())
            }
            _ => None,
        }
    }

    /// Every path the menu offers to open; the page checks they exist before showing it.
    pub fn paths(record: &PackageRecord, env: &dyn UninstallEnv) -> Vec<String> {
        Self::install_folder(record, env).into_iter().collect()
    }

    pub fn for_record(record: &PackageRecord, facts: &MenuFacts<'_>) -> Vec<Entry> {
        Groups::default()
            .group([
                page("Show details", PageAction::Details).icon(Icon::Info),
                Self::timeline_item(record, None),
            ])
            .group([
                Self::folder_item(record, facts),
                Self::uninstall_item(record, facts),
                search_item(Self::search_query(record), facts),
            ])
            .group(Self::copies(record, None))
            .finish()
    }

    fn timeline_item(record: &PackageRecord, at_unix_ms: Option<i64>) -> MenuItem<MenuAction> {
        page(
            "Show in timeline",
            PageAction::ShowInTimeline {
                key: record.key.0.clone(),
                at_unix_ms,
            },
        )
        .icon(Icon::History)
    }

    fn search_query(record: &PackageRecord) -> String {
        [Some(record.name.as_str()), record.publisher.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn folder_item(record: &PackageRecord, facts: &MenuFacts<'_>) -> MenuItem<MenuAction> {
        let Some(folder) = Self::install_folder(record, facts.env) else {
            let on_network = record
                .install_location
                .as_deref()
                .is_some_and(Reveal::is_network);
            return disabled(
                shell(
                    "Open install folder",
                    EntityAction::OpenFolder(Default::default()),
                )
                .icon(Icon::FileText),
                if on_network {
                    NETWORK_FOLDER
                } else {
                    NO_FOLDER
                },
            );
        };
        // An AppImage's install location is the file itself.
        let action = if record.source == PackageSourceKind::AppImage {
            EntityAction::RevealInFolder(folder.clone().into())
        } else {
            EntityAction::OpenFolder(folder.clone().into())
        };
        let item = shell("Open install folder", action).icon(Icon::FileText);
        if facts.path_gone(&folder) {
            disabled(item, PATH_GONE)
        } else {
            item
        }
    }

    fn uninstall_item(record: &PackageRecord, facts: &MenuFacts<'_>) -> MenuItem<MenuAction> {
        let item = page("Uninstall...", PageAction::Uninstall).icon(Icon::Trash);
        match UninstallEntry::for_record_in(record, facts.env) {
            UninstallEntry::NotAvailable { reason } => disabled(item, &reason),
            UninstallEntry::ShowCommand { commands, .. } => match commands.first() {
                Some(command) => item.hint(command.clone()),
                None => item,
            },
            UninstallEntry::Run(_) | UninstallEntry::OpenSettings(_) => item,
        }
    }

    /// The copy items; `details` is the text of "Copy details".
    fn copies(record: &PackageRecord, details: Option<String>) -> Vec<MenuItem<MenuAction>> {
        let mut items = vec![copy("Copy name", record.name.clone(), "name")];
        if let Some(version) = record.version.as_deref().filter(|v| !v.is_empty()) {
            items.push(copy("Copy version", version.to_owned(), "version"));
        }
        if let Some(location) = record
            .install_location
            .as_deref()
            .filter(|l| !l.trim().is_empty())
        {
            items.push(copy(
                "Copy install path",
                display_path(location),
                "install path",
            ));
        }
        items.push(copy(
            "Copy package key",
            record.key.0.clone(),
            "package key",
        ));
        let details = details
            .unwrap_or_else(|| super::super::detail::Detail::Package(record.clone()).copy_text());
        items.push(copy("Copy details", details, "details"));
        items
    }
}

/// The menu of an install event row.
pub struct InstallEventMenu;

impl InstallEventMenu {
    pub fn paths(event: &InstallEvent, env: &dyn UninstallEnv) -> Vec<String> {
        PackageMenu::paths(&event.package, env)
    }

    pub fn for_event(event: &InstallEvent, facts: &MenuFacts<'_>) -> Vec<Entry> {
        let package = &event.package;
        let details = super::super::detail::Detail::Install(event.clone()).copy_text();
        Groups::default()
            .group([
                page("Show details", PageAction::Details).icon(Icon::Info),
                PackageMenu::timeline_item(package, Some(event.ts_unix_ms)),
            ])
            .group([
                PackageMenu::folder_item(package, facts),
                search_item(PackageMenu::search_query(package), facts),
            ])
            .group(PackageMenu::copies(package, Some(details)))
            .finish()
    }
}

/// The menu of a reliability row, in the table and in the timeline list.
pub struct ReliabilityMenu;

impl ReliabilityMenu {
    pub fn paths(event: &ReliabilityEvent) -> Vec<String> {
        ReliabilityActions::for_event(event)
            .paths()
            .map(str::to_owned)
            .collect()
    }

    pub fn for_event(event: &ReliabilityEvent, facts: &MenuFacts<'_>) -> Vec<Entry> {
        let actions = ReliabilityActions::for_event(event);
        let mut navigate = vec![page("Show details", PageAction::Details).icon(Icon::Info)];
        if let Some(key) = &facts.app_package {
            navigate.push(
                page(
                    "Show app timeline",
                    PageAction::ShowInTimeline {
                        key: key.clone(),
                        at_unix_ms: Some(event.ts_unix_ms),
                    },
                )
                .icon(Icon::History),
            );
        }

        let mut outside = Vec::new();
        if let Some(viewer) = &actions.event_viewer {
            outside.push(
                shell(
                    "Open in Event Viewer",
                    EntityAction::OpenEventViewer {
                        channel: viewer.channel.clone(),
                        record_id: viewer.record_id,
                    },
                )
                .icon(Icon::FileText),
            );
        }
        for file in &actions.files {
            let label = if file.label == "Open directory" {
                "Show app in folder"
            } else {
                file.label
            };
            let item = shell(
                label,
                EntityAction::RevealInFolder(file.path.clone().into()),
            )
            .icon(Icon::FileText);
            outside.push(if facts.path_gone(&file.path) {
                disabled(item, PATH_GONE)
            } else {
                item
            });
        }
        if let Some(query) = LikelyCause::for_event(event)
            .map(|cause| cause.search.query())
            .filter(|query| !query.is_empty())
        {
            outside.push(search_item(query, facts));
        }

        let mut copies = vec![copy(
            "Copy details",
            super::super::detail::Detail::Reliability(event.clone()).copy_text(),
            "details",
        )];
        if is_journal_record(event) {
            copies.push(copy(
                "Copy journal command",
                journalctl_command(event),
                "journal command",
            ));
            if let Some(command) = coredumpctl_command(event) {
                copies.push(copy("Copy core dump command", command, "core dump command"));
            }
        }

        Groups::default()
            .group(navigate)
            .group(outside)
            .group(copies)
            .group(Self::service_items(event, facts))
            .finish()
    }

    /// The name of the service a service failure is about: the Windows service name or the
    /// systemd unit.
    pub fn service_name(event: &ReliabilityEvent) -> Option<&str> {
        if event.kind != ReliabilityKind::ServiceFailure {
            return None;
        }
        ["Service", "Unit"]
            .iter()
            .filter_map(|key| event.details.get(*key))
            .map(|name| name.trim())
            .find(|name| !name.is_empty())
    }

    fn service_items(event: &ReliabilityEvent, facts: &MenuFacts<'_>) -> Vec<MenuItem<MenuAction>> {
        let Some(name) = Self::service_name(event).filter(|_| facts.privileged) else {
            return Vec::new();
        };
        let service = EntityRef::Service {
            name: name.to_owned(),
            display: name.to_owned(),
            path: None,
        };
        vec![shell(
            "Restart service",
            EntityAction::Privileged(PrivilegedAction::RestartService(service)),
        )
        .icon(Icon::Trash)
        .hint(APPROVAL_HINT)
        .danger(true)]
    }
}

/// The menu of one label and value row of a detail dialog.
pub struct FieldMenu;

impl FieldMenu {
    pub fn for_field(label: &str, value: &str) -> Vec<Entry> {
        Groups::default()
            .group([
                copy("Copy value", value.to_owned(), "value"),
                copy("Copy label and value", format!("{label}: {value}"), "line"),
            ])
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::features::installs::lib::fixtures::{event, package, reliability};
    use uplink_proto::installs::{InstallEventKind, PackageKey};

    struct Env {
        windows: bool,
        files: Vec<&'static str>,
    }

    impl UninstallEnv for Env {
        fn windows(&self) -> bool {
            self.windows
        }

        fn file_exists(&self, path: &str) -> bool {
            self.files.contains(&path)
        }

        fn system_root(&self) -> Option<String> {
            self.windows.then(|| r"C:\Windows".to_owned())
        }

        fn current_user_sid(&self) -> Option<String> {
            self.windows.then(|| "S-1-5-21-1-2-3-1001".to_owned())
        }
    }

    fn windows() -> Env {
        Env {
            windows: true,
            files: vec![r"C:\Apps\Widget\unins000.exe"],
        }
    }

    fn linux() -> Env {
        Env {
            windows: false,
            files: Vec::new(),
        }
    }

    fn facts(env: &dyn UninstallEnv) -> MenuFacts<'_> {
        MenuFacts {
            env,
            paths: HashMap::new(),
            app_package: None,
            search_provider: Some("DuckDuckGo".into()),
            privileged: true,
        }
    }

    fn items(entries: &[Entry]) -> Vec<&MenuItem<MenuAction>> {
        entries
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(item) => Some(item),
                _ => None,
            })
            .collect()
    }

    fn labels(entries: &[Entry]) -> Vec<String> {
        items(entries).iter().map(|i| i.label.clone()).collect()
    }

    fn find<'a>(entries: &'a [Entry], label: &str) -> &'a MenuItem<MenuAction> {
        items(entries)
            .into_iter()
            .find(|item| item.label == label)
            .unwrap_or_else(|| panic!("no item {label} in {:?}", labels(entries)))
    }

    fn registry_package() -> PackageRecord {
        let mut record = package("Widget");
        record.source = PackageSourceKind::Winget;
        record.install_location = Some(r"C:\Apps\Widget".into());
        record.extra.insert(
            "uninstall_string".into(),
            r#""C:\Apps\Widget\unins000.exe" /SILENT"#.into(),
        );
        record
    }

    #[test]
    fn a_package_with_an_install_location_opens_its_folder() {
        let env = windows();
        let entries = PackageMenu::for_record(&registry_package(), &facts(&env));
        let folder = find(&entries, "Open install folder");
        assert!(folder.enabled);
        assert_eq!(
            folder.action,
            MenuAction::Shell(EntityAction::OpenFolder(r"C:\Apps\Widget".into()))
        );
    }

    #[test]
    fn an_unknown_location_disables_the_folder_with_a_reason() {
        let env = linux();
        let entries = PackageMenu::for_record(&package("Widget"), &facts(&env));
        let folder = find(&entries, "Open install folder");
        assert!(!folder.enabled);
        assert_eq!(folder.hint.as_deref(), Some(NO_FOLDER));
    }

    #[test]
    fn the_folder_falls_back_to_the_uninstaller_directory() {
        let env = windows();
        let mut record = registry_package();
        record.install_location = None;
        assert_eq!(
            PackageMenu::install_folder(&record, &env).as_deref(),
            Some(r"C:\Apps\Widget")
        );
    }

    #[test]
    fn a_missing_folder_is_disabled_with_a_reason() {
        let env = windows();
        let mut facts = facts(&env);
        facts.paths.insert(r"C:\Apps\Widget".into(), false);
        let entries = PackageMenu::for_record(&registry_package(), &facts);
        let folder = find(&entries, "Open install folder");
        assert!(!folder.enabled);
        assert_eq!(folder.hint.as_deref(), Some(PATH_GONE));
    }

    #[test]
    fn a_network_install_location_is_neither_checked_nor_opened() {
        let env = windows();
        for location in [
            r"\\server\share\Widget",
            r"\\?\UNC\server\share\Widget",
            "//server/share/Widget",
            r#""\\server\share\Widget""#,
        ] {
            let mut record = registry_package();
            record.install_location = Some(location.into());
            assert!(PackageMenu::paths(&record, &env).is_empty(), "{location}");
            let entries = PackageMenu::for_record(&record, &facts(&env));
            let folder = find(&entries, "Open install folder");
            assert!(!folder.enabled, "{location}");
            assert_eq!(folder.hint.as_deref(), Some(NETWORK_FOLDER));
        }
    }

    #[test]
    fn an_msix_package_still_lists_uninstall_on_windows() {
        let env = windows();
        let mut record = package("Store App");
        record.source = PackageSourceKind::Msix;
        let entries = PackageMenu::for_record(&record, &facts(&env));
        let uninstall = find(&entries, "Uninstall...");
        assert!(uninstall.enabled);
        assert_eq!(uninstall.action, MenuAction::Page(PageAction::Uninstall));
    }

    #[test]
    fn a_dpkg_package_shows_its_remove_command_on_linux() {
        let env = linux();
        let entries = PackageMenu::for_record(&package("vim"), &facts(&env));
        let uninstall = find(&entries, "Uninstall...");
        assert!(uninstall.enabled);
        assert_eq!(uninstall.hint.as_deref(), Some("sudo apt remove vim"));
    }

    #[test]
    fn an_os_managed_package_disables_uninstall_with_the_reason() {
        let env = windows();
        let mut record = package("Component");
        record.source = PackageSourceKind::Msix;
        record.hidden = true;
        let entries = PackageMenu::for_record(&record, &facts(&env));
        let uninstall = find(&entries, "Uninstall...");
        assert!(!uninstall.enabled);
        assert_eq!(
            uninstall.hint.as_deref(),
            Some(crate::platform::uninstall::OS_MANAGED)
        );
    }

    #[test]
    fn a_package_searches_by_name_and_publisher_and_copies_its_facts() {
        let env = linux();
        let entries = PackageMenu::for_record(&package("Widget"), &facts(&env));
        assert_eq!(
            find(&entries, "Search the web on DuckDuckGo").action,
            MenuAction::Shell(EntityAction::WebSearch("Widget Acme".into()))
        );
        let labels = labels(&entries);
        for expected in [
            "Copy name",
            "Copy version",
            "Copy package key",
            "Copy details",
        ] {
            assert!(labels.contains(&expected.to_owned()), "{expected}");
        }
        assert!(!labels.contains(&"Copy install path".to_owned()));
    }

    #[test]
    fn an_invalid_search_provider_disables_the_search_with_a_reason() {
        let env = linux();
        let mut facts = facts(&env);
        facts.search_provider = None;
        let entries = PackageMenu::for_record(&package("Widget"), &facts);
        let search = find(&entries, "Search the web");
        assert!(!search.enabled);
        assert_eq!(search.hint.as_deref(), Some(SEARCH_SETTINGS_INVALID));
    }

    #[test]
    fn an_appimage_is_shown_in_its_folder_instead_of_opened() {
        let env = linux();
        let mut record = package("Tool");
        record.source = PackageSourceKind::AppImage;
        record.install_location = Some("/home/u/Applications/Tool.AppImage".into());
        let entries = PackageMenu::for_record(&record, &facts(&env));
        assert_eq!(
            find(&entries, "Open install folder").action,
            MenuAction::Shell(EntityAction::RevealInFolder(
                "/home/u/Applications/Tool.AppImage".into()
            ))
        );
    }

    #[test]
    fn an_install_event_scopes_the_timeline_to_its_moment() {
        let env = linux();
        let record = event(InstallEventKind::Installed, 5_000);
        let entries = InstallEventMenu::for_event(&record, &facts(&env));
        assert_eq!(
            find(&entries, "Show in timeline").action,
            MenuAction::Page(PageAction::ShowInTimeline {
                key: PackageKey("Widget".into()).0,
                at_unix_ms: Some(5_000),
            })
        );
        assert!(!labels(&entries).contains(&"Uninstall...".to_owned()));
    }

    fn crash() -> ReliabilityEvent {
        let mut crash = reliability(10);
        crash.source_record_id = 42;
        crash.exe_path = Some(r"C:\Apps\widget.exe".into());
        crash.details = BTreeMap::from([
            ("Event ID".into(), "1000".into()),
            ("Faulting module".into(), "ntdll.dll".into()),
        ]);
        crash
    }

    #[test]
    fn a_windows_crash_offers_event_viewer_the_folder_and_a_search() {
        let env = windows();
        let entries = ReliabilityMenu::for_event(&crash(), &facts(&env));
        let labels = labels(&entries);
        assert!(labels.contains(&"Open in Event Viewer".to_owned()));
        assert!(labels.contains(&"Show app in folder".to_owned()));
        assert!(labels.contains(&"Copy details".to_owned()));
        assert!(!labels.contains(&"Copy journal command".to_owned()));
        assert!(!labels.contains(&"Restart service".to_owned()));
        assert_eq!(
            find(&entries, "Open in Event Viewer").action,
            MenuAction::Shell(EntityAction::OpenEventViewer {
                channel: "Application".into(),
                record_id: 42,
            })
        );
    }

    #[test]
    fn a_journal_record_copies_the_journal_command_and_has_no_event_viewer() {
        let env = linux();
        let mut record = reliability(10);
        record.provider = "systemd-coredump".into();
        record.details.insert(
            "Core file".into(),
            "/var/lib/systemd/coredump/core.1".into(),
        );
        let entries = ReliabilityMenu::for_event(&record, &facts(&env));
        let labels = labels(&entries);
        assert!(labels.contains(&"Copy journal command".to_owned()));
        assert!(!labels.contains(&"Open in Event Viewer".to_owned()));
        assert!(labels.contains(&"Show core file".to_owned()));
    }

    #[test]
    fn a_missing_dump_is_disabled_with_a_reason() {
        let env = windows();
        let mut record = crash();
        record
            .details
            .insert("Dump path".into(), r"C:\Dumps\widget.dmp".into());
        let mut facts = facts(&env);
        facts.paths.insert(r"C:\Dumps\widget.dmp".into(), false);
        let entries = ReliabilityMenu::for_event(&record, &facts);
        let dump = find(&entries, "Show dump file");
        assert!(!dump.enabled);
        assert_eq!(dump.hint.as_deref(), Some(PATH_GONE));
    }

    #[test]
    fn a_service_failure_offers_restart_only_when_privileged_actions_are() {
        let env = windows();
        let mut record = reliability(10);
        record.kind = ReliabilityKind::ServiceFailure;
        record.details.insert("Service".into(), "Spooler".into());
        let entries = ReliabilityMenu::for_event(&record, &facts(&env));
        let restart = find(&entries, "Restart service");
        assert!(restart.danger && restart.enabled);
        assert_eq!(restart.hint.as_deref(), Some(APPROVAL_HINT));
        assert!(matches!(
            &restart.action,
            MenuAction::Shell(EntityAction::Privileged(PrivilegedAction::RestartService(
                EntityRef::Service { name, .. }
            ))) if name == "Spooler"
        ));

        let mut without = facts(&env);
        without.privileged = false;
        let entries = ReliabilityMenu::for_event(&record, &without);
        assert!(!labels(&entries).contains(&"Restart service".to_owned()));
    }

    #[test]
    fn a_systemd_unit_failure_restarts_the_unit() {
        let mut record = reliability(10);
        record.kind = ReliabilityKind::ServiceFailure;
        record
            .details
            .insert("Unit".into(), "backup.service".into());
        assert_eq!(
            ReliabilityMenu::service_name(&record),
            Some("backup.service")
        );
        record.kind = ReliabilityKind::Crash;
        assert_eq!(ReliabilityMenu::service_name(&record), None);
    }

    #[test]
    fn the_app_timeline_needs_a_matching_package() {
        let env = windows();
        let none = ReliabilityMenu::for_event(&crash(), &facts(&env));
        assert!(!labels(&none).contains(&"Show app timeline".to_owned()));

        let mut with = facts(&env);
        with.app_package = Some("Widget".into());
        let entries = ReliabilityMenu::for_event(&crash(), &with);
        assert_eq!(
            find(&entries, "Show app timeline").action,
            MenuAction::Page(PageAction::ShowInTimeline {
                key: "Widget".into(),
                at_unix_ms: Some(10),
            })
        );
    }

    #[test]
    fn a_field_offers_to_copy_its_value() {
        let entries = FieldMenu::for_field("Version", "1.2");
        assert_eq!(labels(&entries), ["Copy value", "Copy label and value"]);
        assert_eq!(
            find(&entries, "Copy label and value").action,
            MenuAction::Shell(EntityAction::CopyText {
                text: "Version: 1.2".into(),
                label: "line"
            })
        );
    }

    #[test]
    fn separators_are_never_leading_trailing_or_doubled() {
        let env = windows();
        let menus = [
            PackageMenu::for_record(&registry_package(), &facts(&env)),
            ReliabilityMenu::for_event(&crash(), &facts(&env)),
        ];
        for entries in menus {
            assert!(!matches!(entries.first(), Some(MenuEntry::Separator)));
            assert!(!matches!(entries.last(), Some(MenuEntry::Separator)));
            assert!(!entries
                .windows(2)
                .any(|w| matches!(w, [MenuEntry::Separator, MenuEntry::Separator])));
        }
    }
}
