//! Opens the context menu of a Network row and carries out the actions that stay on the screen.

use std::sync::Arc;

use iced::{Point, Task};
use uplink_core::flatpak::Flatpak;
use uplink_host::shell_actions::ServiceGuis;

use super::actions::{MenuContext, NetworkAction, NetworkActions, NetworkMenu, Surface};
use super::lib::process_clock::ProcessClock;
use super::lib::targets::{AppTarget, HostTarget};
use super::map::{self, GeoPoint};
use super::{Message, State, HISTORY_TAB, MAP_TAB};
use crate::kit::context_area::ContextTrigger;
use crate::kit::table::TableMessage;
use crate::kit::toast::ToastOptions;
use crate::shell::ctx::AppCtx;
use crate::shell::entity_menu::{EntityMenuRequest, LookupLabels};

/// The table a row message came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowSource {
    Live,
    LiveDetail,
    Hosts,
    HostDetail,
    History,
    Map,
}

impl RowSource {
    fn surface(self) -> Surface {
        match self {
            Self::Live | Self::LiveDetail => Surface::Live,
            Self::Hosts | Self::HostDetail => Surface::Hosts,
            Self::History => Surface::History,
            Self::Map => Surface::Map,
        }
    }
}

/// A menu request whose binary check finished. It owns its targets, so rows rebuilt while the
/// check ran or the menu is open do not change what the menu acts on.
#[derive(Debug, Clone)]
pub struct PendingMenu {
    surface: Surface,
    app: Option<AppTarget>,
    host: Option<HostTarget>,
    trigger: ContextTrigger,
    path_exists: Option<bool>,
}

type Targets = (Option<AppTarget>, Option<HostTarget>);

impl State {
    /// Starts a menu for the row a table message names, when the message asks for one.
    pub(super) fn row_menu(&self, source: RowSource, message: &TableMessage) -> Task<Message> {
        let TableMessage::Context { row, trigger } = *message else {
            return Task::none();
        };
        let Some((app, host)) = self.row_targets(source, row) else {
            return Task::none();
        };
        self.request_menu(source.surface(), app, host, trigger)
    }

    /// Starts the menu of the map marker `id` that was right-pressed at `position`: the app and
    /// server of its first row, or the region menu for a cluster.
    pub(super) fn marker_menu(
        &self,
        id: &str,
        position: Point,
        geo: Option<GeoPoint>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(row) = self.map.marker_row(id) else {
            return Task::none();
        };
        let trigger = ContextTrigger::Pointer(position);
        if row.clustered {
            let menu = NetworkMenu::region(&row.endpoint.host, geo);
            ctx.request_entity_menu(EntityMenuRequest::custom(menu, trigger));
            return Task::none();
        }
        let unwrap = |app: Option<&Arc<AppTarget>>| app.map(|app| AppTarget::clone(app));
        let host = row.host_target.as_deref().cloned();
        self.request_menu(Surface::Map, unwrap(row.app_target.as_ref()), host, trigger)
    }

    fn row_targets(&self, source: RowSource, row: usize) -> Option<Targets> {
        let unwrap = |app: Option<&std::sync::Arc<AppTarget>>,
                      host: Option<&std::sync::Arc<HostTarget>>| {
            (
                app.map(|app| AppTarget::clone(app)),
                host.map(|host| HostTarget::clone(host)),
            )
        };
        Some(match source {
            RowSource::Live => {
                let row = self.live.row(row)?;
                unwrap(Some(&row.app_target), None)
            }
            RowSource::Hosts => {
                let row = self.hosts.row(row)?;
                unwrap(None, Some(&row.host_target))
            }
            RowSource::LiveDetail => {
                let row = self.live_detail.row(row)?;
                unwrap(row.app_target.as_ref(), row.host_target.as_ref())
            }
            RowSource::HostDetail => {
                let row = self.host_detail.row(row)?;
                unwrap(row.app_target.as_ref(), row.host_target.as_ref())
            }
            RowSource::History => {
                let row = self.history_entries.row_at(row)?;
                unwrap(row.app_target.as_ref(), row.host_target.as_ref())
            }
            RowSource::Map => {
                let row = self.map.entry_row(row)?;
                unwrap(row.app_target.as_ref(), row.host_target.as_ref())
            }
        })
    }

    /// First step of opening a menu: checks off the UI thread whether the binary still exists.
    pub(super) fn request_menu(
        &self,
        surface: Surface,
        app: Option<AppTarget>,
        host: Option<HostTarget>,
        trigger: ContextTrigger,
    ) -> Task<Message> {
        if app.is_none() && host.is_none() {
            return Task::none();
        }
        let path = app.as_ref().and_then(|app| app.exe_path.clone());
        let ready = move |path_exists: Option<bool>| {
            Message::MenuReady(Box::new(PendingMenu {
                surface,
                app,
                host,
                trigger,
                path_exists,
            }))
        };
        match path {
            Some(path) => Task::perform(NetworkActions::binary_exists(path), move |exists| {
                ready(Some(exists))
            }),
            None => Task::done(ready(None)),
        }
    }

    /// Second step: builds the menu and hands it to the shell.
    pub(super) fn open_menu(&mut self, pending: PendingMenu, ctx: &mut AppCtx) {
        let PendingMenu {
            surface,
            app,
            host,
            trigger,
            path_exists,
        } = pending;
        let app = app.map(|app| self.with_live_process(app));
        let cx = MenuContext {
            privileged_available: ctx.connection.is_connected(),
            path_exists,
            labels: LookupLabels::from_builder(&ctx.url_builder()),
            service_guis: self.service_guis.clone(),
            ..MenuContext::new(surface)
        };
        let menu = NetworkMenu::build(app.as_ref(), host.as_ref(), &cx);
        if !menu.is_empty() {
            ctx.request_entity_menu(EntityMenuRequest::custom(menu, trigger));
        }
    }

    /// The app with the pid and start time of its process as the live feed shows it now.
    fn with_live_process(&self, app: AppTarget) -> AppTarget {
        let Some(view) = self.feed.view() else {
            return AppTarget {
                pid: None,
                process_start: None,
                ..app
            };
        };
        let live = app.with_live_pid(view);
        let sandboxed = Flatpak::is_active();
        let start = live
            .pid
            .and_then(|pid| ProcessClock::start_of_reported(pid, sandboxed));
        live.with_process_start(start)
    }

    /// Looks for installed service managers once; they only exist on Linux desktops.
    pub(super) fn probe_service_guis(&mut self) -> Task<Message> {
        if self.guis_probed || cfg!(windows) {
            return Task::none();
        }
        self.guis_probed = true;
        Task::perform(
            async {
                tokio::task::spawn_blocking(ServiceGuis::detect)
                    .await
                    .unwrap_or_default()
            },
            Message::ServiceGuisFound,
        )
    }

    /// Carries out an action of a menu item that stays on this screen.
    pub(super) fn run_action(&mut self, action: NetworkAction, ctx: &mut AppCtx) -> Task<Message> {
        match action {
            NetworkAction::ShowHistory(scope) => self.update(Message::OpenHistory(scope), ctx),
            NetworkAction::ZoomToRegion(geo) => {
                self.update(Message::Map(map::Message::ZoomToRegion(geo)), ctx)
            }
            NetworkAction::FilterToHost(text) => match self.tabs.selected() {
                HISTORY_TAB => {
                    self.history_entries.set_filter(text);
                    Task::none()
                }
                MAP_TAB => self.update(Message::Map(map::Message::Filter(text)), ctx),
                _ => self.update(Message::Filter(text), ctx),
            },
            other => NetworkActions::launch(&other).unwrap_or_else(Task::none),
        }
    }

    pub(super) fn action_done(result: Result<(), String>, ctx: &mut AppCtx) {
        if let Err(message) = result {
            ctx.toast(ToastOptions::error(message).title("Action failed"));
        }
    }
}
