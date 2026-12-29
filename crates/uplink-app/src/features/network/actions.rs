//! The context menu of a Network row: what it offers for an app and a remote host, and how
//! the actions that stay on this screen are carried out.
//!
//! Actions the shell already knows (copy, reveal, lookups, ending a process) are sent to it as
//! [`EntityAction`]s; only the rest come back to the Network screen as [`NetworkAction`]s.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use iced::Task;
use uplink_core::flatpak::Flatpak;
use uplink_host::shell_actions::{open_services_console, ServiceGui, ShellActions};

use super::lib::targets::{AppTarget, HostTarget};
use super::map::GeoPoint;
use super::{HistoryScope, Message};
use crate::features::FeatureMessage;
use crate::kit::context_menu::{ContextMenu, MenuEntry, MenuItem};
use crate::kit::icon::Icon;
use crate::platform::uninstall::shell_quote;
use crate::shell::app::Message as ShellMessage;
use crate::shell::entity_menu::{EntityAction, EntityRef, LookupLabels, PrivilegedAction};

/// The part of the Network screen a menu was opened on; it decides which scope items show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    History,
    NewApps,
    Live,
    Hosts,
    Map,
}

impl Surface {
    /// Whether the table of this surface has a text filter that matches remote hosts.
    fn filters_by_host(self) -> bool {
        matches!(self, Self::History | Self::NewApps | Self::Map)
    }
}

/// One thing a Network menu item does.
#[derive(Debug, Clone, PartialEq)]
pub enum NetworkAction {
    RevealBinary(String),
    OpenServicesConsole,
    OpenServiceGui(ServiceGui),
    Copy {
        text: String,
        label: &'static str,
    },
    LookupIp(IpAddr),
    SearchWeb(String),
    /// Opens the History tab on one app.
    ShowHistory(HistoryScope),
    /// Narrows the table under the pointer to one remote host.
    FilterToHost(String),
    /// Centres the map on a region.
    ZoomToRegion(GeoPoint),
    /// Ends the process; the shell asks for confirmation and approval.
    EndProcess(EntityRef),
    /// Stops the service; the shell asks for confirmation and approval.
    StopService(EntityRef),
}

impl NetworkAction {
    /// The shell action that carries this out, for the ones the shell owns.
    fn shell_action(&self) -> Option<EntityAction> {
        Some(match self {
            Self::RevealBinary(path) => EntityAction::RevealInFolder(PathBuf::from(path)),
            Self::Copy { text, label } => EntityAction::CopyText {
                text: text.clone(),
                label,
            },
            Self::LookupIp(ip) => EntityAction::IpLookup(*ip),
            Self::SearchWeb(text) => EntityAction::WebSearch(text.clone()),
            Self::EndProcess(entity) => {
                EntityAction::Privileged(PrivilegedAction::KillProcess(entity.clone()))
            }
            Self::StopService(entity) => {
                EntityAction::Privileged(PrivilegedAction::StopService(entity.clone()))
            }
            Self::OpenServicesConsole
            | Self::OpenServiceGui(_)
            | Self::ZoomToRegion(_)
            | Self::ShowHistory(_)
            | Self::FilterToHost(_) => return None,
        })
    }

    /// The message a menu item sends when chosen.
    pub fn into_message(self) -> ShellMessage {
        match self.shell_action() {
            Some(action) => ShellMessage::EntityAction(action),
            None => ShellMessage::Feature(Box::new(FeatureMessage::Network(Message::Action(self)))),
        }
    }
}

/// What the page knows when it opens a menu.
#[derive(Debug, Clone)]
pub struct MenuContext {
    pub surface: Surface,
    /// The service that ends processes and stops services is connected.
    pub privileged_available: bool,
    /// Whether the app's binary still exists; `None` when it was not checked.
    pub path_exists: Option<bool>,
    pub labels: LookupLabels,
    pub service_guis: Vec<ServiceGui>,
    pub windows: bool,
    /// Inside a Flatpak, where the start time of a listed process cannot be read.
    pub sandboxed: bool,
}

impl MenuContext {
    pub fn new(surface: Surface) -> Self {
        Self {
            surface,
            privileged_available: false,
            path_exists: None,
            labels: LookupLabels::default(),
            service_guis: Vec::new(),
            windows: cfg!(windows),
            sandboxed: Flatpak::is_active(),
        }
    }
}

const SETTINGS_INVALID: &str = "The lookup address in Settings is not valid";

/// Builds the menu entries of a row.
pub struct NetworkMenu;

impl NetworkMenu {
    /// The themed menu of a row, its items sending messages to the shell.
    pub fn build(
        app: Option<&AppTarget>,
        host: Option<&HostTarget>,
        cx: &MenuContext,
    ) -> ContextMenu<ShellMessage> {
        let mut menu = ContextMenu::new().header(Self::header(app, host));
        for entry in Self::for_app_and_host(app, host, cx) {
            menu.push(entry);
        }
        menu.fit_width().map(NetworkAction::into_message)
    }

    /// The menu of a marker that stands for a whole region: no app or server applies.
    pub fn region(label: &str, geo: Option<GeoPoint>) -> ContextMenu<ShellMessage> {
        let mut menu = ContextMenu::new().header(label.to_owned());
        if let Some(geo) = geo {
            menu.push(MenuEntry::Item(
                MenuItem::new("Zoom to region", NetworkAction::ZoomToRegion(geo))
                    .icon(Icon::Network),
            ));
        }
        menu.push(MenuEntry::Item(
            MenuItem::new(
                "Copy region name",
                NetworkAction::Copy {
                    text: label.to_owned(),
                    label: "region name",
                },
            )
            .icon(Icon::Copy),
        ));
        menu.fit_width().map(NetworkAction::into_message)
    }

    /// The entries in groups: the app, the host, the scope and, last, what changes the machine.
    /// A row with neither an app nor a host has no menu.
    pub fn for_app_and_host(
        app: Option<&AppTarget>,
        host: Option<&HostTarget>,
        cx: &MenuContext,
    ) -> Vec<MenuEntry<NetworkAction>> {
        let groups = [
            app.map(|app| Self::app_group(app, cx)),
            host.map(|host| Self::host_group(host, cx)),
            Some(Self::scope_group(app, host, cx)),
            app.map(|app| Self::privileged_group(app, cx)),
        ];
        let mut entries = Vec::new();
        for group in groups.into_iter().flatten().filter(|g| !g.is_empty()) {
            if !entries.is_empty() {
                entries.push(MenuEntry::Separator);
            }
            entries.extend(group.into_iter().map(MenuEntry::Item));
        }
        entries
    }

    fn header(app: Option<&AppTarget>, host: Option<&HostTarget>) -> String {
        match (app, host) {
            (Some(app), Some(host)) => format!("{}\n{}", app.display_name, Self::endpoint(host)),
            (Some(app), None) => match &app.exe_path {
                Some(path) => format!(
                    "{}\n{}",
                    app.display_name,
                    uplink_core::DisplayPath::normalise(path)
                ),
                None => app.display_name.clone(),
            },
            (None, Some(host)) => match &host.host {
                Some(name) => format!("{name}\n{}", host.ip),
                None => host.ip.to_string(),
            },
            (None, None) => String::new(),
        }
    }

    fn endpoint(host: &HostTarget) -> String {
        match host.port {
            Some(port) => format!("{}:{port}", host.label()),
            None => host.label(),
        }
    }

    fn app_group(app: &AppTarget, cx: &MenuContext) -> Vec<MenuItem<NetworkAction>> {
        let mut group = Vec::new();
        let reveal = |path: &str| {
            MenuItem::new(
                "Show in folder",
                NetworkAction::RevealBinary(path.to_owned()),
            )
            .icon(Icon::FileText)
        };
        group.push(match (&app.exe_path, cx.path_exists) {
            (None, _) => reveal("").enabled(false).hint("Binary path unknown"),
            (Some(path), Some(false)) => reveal(path).enabled(false).hint("File no longer exists"),
            (Some(path), _) => reveal(path),
        });
        if cx.windows && !app.services.is_empty() {
            group.push(
                MenuItem::new("Open Services console", NetworkAction::OpenServicesConsole)
                    .icon(Icon::MonitorCog)
                    .hint(format!("Find {}", app.services.join(", "))),
            );
        }
        if !cx.windows {
            if let Some(unit) = &app.systemd_unit {
                group.push(
                    MenuItem::new(
                        "Copy service status command",
                        NetworkAction::Copy {
                            text: Self::status_command(unit),
                            label: "service status command",
                        },
                    )
                    .icon(Icon::Copy),
                );
                for gui in &cx.service_guis {
                    group.push(
                        MenuItem::new(
                            format!("Open in {}", gui.name()),
                            NetworkAction::OpenServiceGui(gui.clone()),
                        )
                        .icon(Icon::MonitorCog)
                        .hint(format!("Find {unit}")),
                    );
                }
            }
        }
        let copy_path = match &app.exe_path {
            Some(path) => MenuItem::new(
                "Copy path",
                NetworkAction::Copy {
                    text: uplink_core::DisplayPath::normalise(path).into_owned(),
                    label: "path",
                },
            ),
            None => MenuItem::new(
                "Copy path",
                NetworkAction::Copy {
                    text: String::new(),
                    label: "path",
                },
            )
            .enabled(false)
            .hint("Binary path unknown"),
        };
        group.push(copy_path.icon(Icon::Copy));
        group.push(
            MenuItem::new(
                "Copy process name",
                NetworkAction::Copy {
                    text: app.display_name.clone(),
                    label: "process name",
                },
            )
            .icon(Icon::Copy),
        );
        group
    }

    /// The unit name comes from a cgroup folder that another user can choose, and the command
    /// is pasted into a shell.
    fn status_command(unit: &str) -> String {
        let unit: String = unit.chars().filter(|c| !c.is_control()).collect();
        // A leading dash would be read as an option.
        let end_of_options = if unit.starts_with('-') { "-- " } else { "" };
        format!("systemctl status {end_of_options}{}", shell_quote(&unit))
    }

    fn host_group(host: &HostTarget, cx: &MenuContext) -> Vec<MenuItem<NetworkAction>> {
        let mut group = Vec::new();
        let lookup = |label: String| {
            MenuItem::new(label, NetworkAction::LookupIp(host.ip)).icon(Icon::Network)
        };
        group.push(if !host.is_public() {
            lookup("Look up IP address".into())
                .enabled(false)
                .hint("Private address")
        } else {
            match &cx.labels.ip {
                Some(provider) => lookup(format!("Look up IP address on {provider}")),
                None => lookup("Look up IP address".into())
                    .enabled(false)
                    .hint(SETTINGS_INVALID),
            }
        });
        if let Some(name) = &host.host {
            let search = |label: String| {
                MenuItem::new(label, NetworkAction::SearchWeb(name.clone())).icon(Icon::Network)
            };
            group.push(match &cx.labels.search {
                Some(provider) => search(format!("Search the web for host on {provider}")),
                None => search("Search the web for host".into())
                    .enabled(false)
                    .hint(SETTINGS_INVALID),
            });
        }
        let copy = |label: &'static str, shown: &str, text: String| {
            MenuItem::new(shown, NetworkAction::Copy { text, label }).icon(Icon::Copy)
        };
        group.push(copy("IP address", "Copy IP", host.ip.to_string()));
        if let Some(name) = &host.host {
            group.push(copy("host name", "Copy host", name.clone()));
        }
        if let Some(port) = host.port {
            group.push(copy("port", "Copy port", port.to_string()));
            group.push(copy(
                "address and port",
                "Copy IP:port",
                SocketAddr::new(host.ip, port).to_string(),
            ));
        }
        group
    }

    fn scope_group(
        app: Option<&AppTarget>,
        host: Option<&HostTarget>,
        cx: &MenuContext,
    ) -> Vec<MenuItem<NetworkAction>> {
        let mut group = Vec::new();
        if let Some(app) = app {
            let label = if cx.surface == Surface::History {
                "Show only this app"
            } else {
                "Show history of this app"
            };
            let item = MenuItem::new(
                label,
                NetworkAction::ShowHistory(HistoryScope {
                    app_identity_id: app.app_identity_id.clone(),
                    display_name: app.display_name.clone(),
                }),
            )
            .icon(Icon::History);
            group.push(if app.app_identity_id.starts_with("event:") {
                item.enabled(false).hint("This record has no app identity")
            } else {
                item
            });
        }
        if let (Some(host), true) = (host, cx.surface.filters_by_host()) {
            group.push(
                MenuItem::new(
                    "Show only this host",
                    NetworkAction::FilterToHost(host.label()),
                )
                .icon(Icon::Network),
            );
        }
        group
    }

    fn privileged_group(app: &AppTarget, cx: &MenuContext) -> Vec<MenuItem<NetworkAction>> {
        if !cx.privileged_available {
            return Vec::new();
        }
        let mut group = Vec::new();
        let end = |action: NetworkAction| {
            MenuItem::new("End process", action)
                .icon(Icon::Trash)
                .danger(true)
        };
        let process = match (app.pid, app.process_start) {
            (Some(pid), Some(start)) => Some(EntityRef::Process {
                pid,
                start,
                image: Self::image_name(app),
                path: app.exe_path.as_ref().map(PathBuf::from),
            }),
            _ => None,
        };
        group.push(match process {
            _ if app.system_process => end(NetworkAction::EndProcess(Self::placeholder()))
                .enabled(false)
                .hint("System process"),
            None if cx.sandboxed && app.pid.is_some() => {
                end(NetworkAction::EndProcess(Self::placeholder()))
                    .enabled(false)
                    .hint("In a Flatpak, end it from Resources")
            }
            Some(entity) => {
                end(NetworkAction::EndProcess(entity)).hint("Needs administrator approval")
            }
            None => end(NetworkAction::EndProcess(Self::placeholder()))
                .enabled(false)
                .hint("Not running"),
        });
        // The agent can only control Windows services, and a shared service process hosts
        // several, so stopping one would be ambiguous.
        if let ([name], true) = (app.services.as_slice(), cx.windows) {
            group.push(
                MenuItem::new(
                    "Stop service",
                    NetworkAction::StopService(EntityRef::Service {
                        name: name.clone(),
                        display: app.display_name.clone(),
                        path: app.exe_path.as_ref().map(PathBuf::from),
                    }),
                )
                .icon(Icon::Trash)
                .danger(true)
                .hint("Needs administrator approval"),
            );
        }
        group
    }

    fn image_name(app: &AppTarget) -> String {
        app.exe_path
            .as_deref()
            .and_then(|path| path.rsplit(['\\', '/']).next())
            .filter(|name| !name.is_empty())
            .unwrap_or(&app.display_name)
            .to_owned()
    }

    /// The action of a disabled item, which never runs.
    fn placeholder() -> EntityRef {
        EntityRef::Host(String::new())
    }
}

/// Runs the actions that stay on the Network screen.
pub struct NetworkActions;

impl NetworkActions {
    /// The OS launch of `action`, with the result as the message to deliver; `None` for actions
    /// that change the screen instead.
    pub fn launch(action: &NetworkAction) -> Option<Task<Message>> {
        let done = |result: Result<(), uplink_host::shell_actions::ShellActionError>| {
            Message::ActionDone(result.map_err(|error| {
                tracing::warn!(%error, "could not open the service manager");
                crate::copy::shell_action_failed(&error)
            }))
        };
        match action {
            NetworkAction::OpenServicesConsole => Some(Task::perform(
                async {
                    tokio::task::spawn_blocking(open_services_console)
                        .await
                        .unwrap_or_else(|error| {
                            Err(uplink_host::shell_actions::ShellActionError::Launch(
                                error.to_string(),
                            ))
                        })
                },
                done,
            )),
            NetworkAction::OpenServiceGui(gui) => {
                let gui = gui.clone();
                Some(Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || gui.launch())
                            .await
                            .unwrap_or_else(|error| {
                                Err(uplink_host::shell_actions::ShellActionError::Launch(
                                    error.to_string(),
                                ))
                            })
                    },
                    done,
                ))
            }
            _ => None,
        }
    }

    /// Whether the app's binary exists, checked off the UI thread before a menu opens.
    pub async fn binary_exists(path: String) -> bool {
        ShellActions::is_available_async(path).await
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::actions::ProcessStart;

    use super::*;

    fn app() -> AppTarget {
        AppTarget {
            app_identity_id: "curl".into(),
            display_name: "Curl".into(),
            exe_path: Some(r"C:\tools\curl.exe".into()),
            services: vec!["Dnscache".into()],
            systemd_unit: None,
            pid: Some(812),
            process_start: Some(ProcessStart::NativeTicks(5)),
            system_process: false,
        }
    }

    fn host(ip: &str) -> HostTarget {
        HostTarget {
            ip: ip.parse().unwrap(),
            port: Some(443),
            host: Some("one.one.one.one".into()),
        }
    }

    fn context(surface: Surface, windows: bool) -> MenuContext {
        MenuContext {
            privileged_available: true,
            labels: LookupLabels {
                ip: Some("ipinfo.io".into()),
                host: None,
                search: Some("DuckDuckGo".into()),
            },
            windows,
            ..MenuContext::new(surface)
        }
    }

    fn items(entries: &[MenuEntry<NetworkAction>]) -> Vec<&MenuItem<NetworkAction>> {
        entries
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(item) => Some(item),
                _ => None,
            })
            .collect()
    }

    fn labels(entries: &[MenuEntry<NetworkAction>]) -> Vec<&str> {
        items(entries).iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn a_live_windows_service_row_offers_every_group() {
        let entries = NetworkMenu::for_app_and_host(
            Some(&app()),
            Some(&host("1.1.1.1")),
            &context(Surface::Live, true),
        );
        assert_eq!(
            labels(&entries),
            [
                "Show in folder",
                "Open Services console",
                "Copy path",
                "Copy process name",
                "Look up IP address on ipinfo.io",
                "Search the web for host on DuckDuckGo",
                "Copy IP",
                "Copy host",
                "Copy port",
                "Copy IP:port",
                "Show history of this app",
                "End process",
                "Stop service",
            ]
        );
        let end = items(&entries)
            .into_iter()
            .find(|i| i.label == "End process")
            .unwrap();
        assert!(end.enabled && end.danger);
    }

    #[test]
    fn end_process_needs_a_running_process() {
        let mut target = app();
        target.pid = None;
        let entries =
            NetworkMenu::for_app_and_host(Some(&target), None, &context(Surface::History, true));
        let end = items(&entries)
            .into_iter()
            .find(|i| i.label == "End process")
            .unwrap();
        assert!(!end.enabled);
        assert_eq!(end.hint.as_deref(), Some("Not running"));
    }

    #[test]
    fn a_flatpak_says_where_to_end_a_process_it_cannot_identify() {
        let mut target = app();
        target.process_start = None;
        let mut cx = context(Surface::History, false);
        cx.sandboxed = true;
        let entries = NetworkMenu::for_app_and_host(Some(&target), None, &cx);
        let end = items(&entries)
            .into_iter()
            .find(|i| i.label == "End process")
            .unwrap();
        assert!(!end.enabled);
        assert_eq!(
            end.hint.as_deref(),
            Some("In a Flatpak, end it from Resources")
        );
    }

    #[test]
    fn a_system_process_shows_the_items_disabled() {
        let mut target = app();
        target.system_process = true;
        let entries =
            NetworkMenu::for_app_and_host(Some(&target), None, &context(Surface::Live, true));
        let end = items(&entries)
            .into_iter()
            .find(|i| i.label == "End process")
            .unwrap();
        assert_eq!(end.hint.as_deref(), Some("System process"));
    }

    #[test]
    fn the_privileged_group_needs_the_service() {
        let mut cx = context(Surface::Live, true);
        cx.privileged_available = false;
        let entries = NetworkMenu::for_app_and_host(Some(&app()), None, &cx);
        assert!(!labels(&entries).contains(&"End process"));
    }

    #[test]
    fn a_shared_service_process_has_no_stop_service() {
        let mut target = app();
        target.services = vec!["Dnscache".into(), "Wcmsvc".into()];
        let entries =
            NetworkMenu::for_app_and_host(Some(&target), None, &context(Surface::Live, true));
        assert!(!labels(&entries).contains(&"Stop service"));
        assert!(labels(&entries).contains(&"Open Services console"));
    }

    #[test]
    fn a_private_address_cannot_be_looked_up() {
        let entries = NetworkMenu::for_app_and_host(
            None,
            Some(&host("192.168.1.9")),
            &context(Surface::Hosts, true),
        );
        let lookup = items(&entries)
            .into_iter()
            .find(|i| i.label == "Look up IP address")
            .unwrap();
        assert!(!lookup.enabled);
        assert_eq!(lookup.hint.as_deref(), Some("Private address"));
    }

    #[test]
    fn an_unknown_binary_disables_show_in_folder() {
        let mut target = app();
        target.exe_path = None;
        let entries =
            NetworkMenu::for_app_and_host(Some(&target), None, &context(Surface::NewApps, true));
        let reveal = items(&entries)[0];
        assert!(!reveal.enabled);
        assert_eq!(reveal.hint.as_deref(), Some("Binary path unknown"));
        let mut cx = context(Surface::NewApps, true);
        cx.path_exists = Some(false);
        let entries = NetworkMenu::for_app_and_host(Some(&app()), None, &cx);
        assert_eq!(
            items(&entries)[0].hint.as_deref(),
            Some("File no longer exists")
        );
    }

    #[test]
    fn the_history_surface_says_show_only_this_app() {
        let entries = NetworkMenu::for_app_and_host(
            Some(&app()),
            Some(&host("1.1.1.1")),
            &context(Surface::History, true),
        );
        let labels = labels(&entries);
        assert!(labels.contains(&"Show only this app"));
        assert!(labels.contains(&"Show only this host"));
        assert!(!labels.contains(&"Show history of this app"));
    }

    #[test]
    fn tables_whose_filter_ignores_hosts_have_no_host_filter() {
        let entries = NetworkMenu::for_app_and_host(
            Some(&app()),
            Some(&host("1.1.1.1")),
            &context(Surface::Live, true),
        );
        assert!(!labels(&entries).contains(&"Show only this host"));
    }

    #[test]
    fn a_cluster_row_has_no_menu() {
        let entries = NetworkMenu::for_app_and_host(None, None, &context(Surface::Map, true));
        assert!(entries.is_empty());
    }

    #[test]
    fn the_status_command_quotes_a_hostile_unit_name() {
        let copied = |unit: &str| {
            let mut target = app();
            target.systemd_unit = Some(unit.into());
            let entries =
                NetworkMenu::for_app_and_host(Some(&target), None, &context(Surface::Live, false));
            items(&entries)
                .into_iter()
                .find(|item| item.label == "Copy service status command")
                .map(|item| item.action.clone())
        };
        for (unit, command) in [
            ("curl.service", "systemctl status curl.service"),
            ("x;id;.service", "systemctl status 'x;id;.service'"),
            ("x\n\u{1b}id.service", "systemctl status xid.service"),
            ("-Hme@host.service", "systemctl status -- -Hme@host.service"),
        ] {
            assert_eq!(
                copied(unit),
                Some(NetworkAction::Copy {
                    text: command.into(),
                    label: "service status command",
                }),
                "{unit:?}"
            );
        }
    }

    #[test]
    fn linux_offers_the_status_command_and_the_installed_gui() {
        let mut target = app();
        target.services.clear();
        target.systemd_unit = Some("curl.service".into());
        let mut cx = context(Surface::Live, false);
        cx.service_guis = vec![ServiceGui::Cockpit];
        let entries = NetworkMenu::for_app_and_host(Some(&target), None, &cx);
        let shown = labels(&entries);
        assert!(shown.contains(&"Copy service status command"));
        assert!(shown.contains(&"Open in Cockpit"));
        assert!(!shown.contains(&"Open Services console"));
        assert!(!shown.contains(&"Stop service"));
        cx.service_guis.clear();
        let entries = NetworkMenu::for_app_and_host(Some(&target), None, &cx);
        assert!(!labels(&entries).iter().any(|l| l.starts_with("Open in")));
    }

    #[test]
    fn copy_ip_port_brackets_an_ipv6_address() {
        let entries = NetworkMenu::for_app_and_host(
            None,
            Some(&host("2606:4700::1111")),
            &context(Surface::Hosts, true),
        );
        let copy = items(&entries)
            .into_iter()
            .find(|i| i.label == "Copy IP:port")
            .unwrap();
        assert_eq!(
            copy.action,
            NetworkAction::Copy {
                text: "[2606:4700::1111]:443".into(),
                label: "address and port"
            }
        );
    }

    #[test]
    fn shell_owned_actions_go_to_the_shell() {
        let copy = NetworkAction::Copy {
            text: "1.1.1.1".into(),
            label: "IP address",
        };
        assert!(matches!(
            copy.into_message(),
            ShellMessage::EntityAction(EntityAction::CopyText { ref text, .. }) if text == "1.1.1.1"
        ));
        assert!(matches!(
            NetworkAction::OpenServicesConsole.into_message(),
            ShellMessage::Feature(_)
        ));
        let end = NetworkAction::EndProcess(EntityRef::Process {
            pid: 1,
            start: ProcessStart::NativeTicks(1),
            image: "x.exe".into(),
            path: None,
        });
        assert!(matches!(
            end.into_message(),
            ShellMessage::EntityAction(EntityAction::Privileged(PrivilegedAction::KillProcess(_)))
        ));
    }

    #[test]
    fn the_built_menu_names_the_app_and_host() {
        let menu = NetworkMenu::build(
            Some(&app()),
            Some(&host("1.1.1.1")),
            &context(Surface::Live, true),
        );
        assert!(!menu.is_empty());
        assert!(matches!(
            &menu.entries()[0],
            MenuEntry::Header(text) if text == "Curl\none.one.one.one:443"
        ));
    }

    #[test]
    fn a_region_menu_has_no_app_or_host_items() {
        let menu = NetworkMenu::region("Sweden", Some(GeoPoint::new(18.0, 59.3)));
        let labels: Vec<_> = menu
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(item) => Some(item.label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Zoom to region", "Copy region name"]);
        assert_eq!(NetworkMenu::region("Sweden", None).entries().len(), 2);
    }
}
