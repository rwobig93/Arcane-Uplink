//! Runs the actions of entity menus and opens the menus themselves.
//!
//! OS actions go through `uplink_host::shell_actions`; every failure becomes a toast. Actions
//! that change the machine (end a process, stop a service, delete a file) open the shell-owned
//! [`EntityActionFlow`].

use iced::Task;
use uplink_host::shell_actions::{Outcome, ShellActionError, ShellActions};
use uplink_proto::actions::KillMode;

use super::app::Message;
use super::ctx::AppCtx;
use super::entity_menu::{
    EntityAction, EntityMenuBuilder, EntityMenuContext, EntityMenuRequest, EntityRef, LookupLabels,
    PrivilegedAction,
};
use super::popup::{Anchor, PopupKind, PopupRequest};
use super::scope::RouteScope;
use crate::entity::{EntityActionFlow, EntityTarget, EntityVerb};
use crate::features::Route;
use crate::kit::context_area::ContextTrigger;
use crate::kit::toast::ToastOptions;

/// Menus taller than this scroll instead of running off a small window.
const MAX_MENU_HEIGHT: f32 = 560.0;

/// A menu request whose path check finished.
#[derive(Debug, Clone)]
pub struct EntityMenuReady {
    pub request: EntityMenuRequest,
    pub path_exists: Option<bool>,
}

/// The shell side of entity menus.
pub struct EntityShell;

impl EntityShell {
    /// First step of opening a menu: checks off the UI thread whether the entity's path still
    /// exists, then continues with [`Message::EntityMenuReady`].
    pub fn request_menu(request: EntityMenuRequest) -> Task<Message> {
        let ready = |request: EntityMenuRequest| {
            move |path_exists: Option<bool>| {
                Message::EntityMenuReady(Box::new(EntityMenuReady {
                    request,
                    path_exists,
                }))
            }
        };
        match request.entity.as_ref().and_then(EntityRef::path) {
            Some(path) => {
                let path = path.to_string_lossy().into_owned();
                let next = ready(request);
                Task::perform(ShellActions::is_available_async(path), move |exists| {
                    next(Some(exists))
                })
            }
            None => Task::done(ready(request)(None)),
        }
    }

    /// Second step: builds the menu and asks the popup host to show it.
    pub fn open_menu(ctx: &AppCtx, ready: EntityMenuReady) -> Task<Message> {
        let EntityMenuReady {
            request,
            path_exists,
        } = ready;
        let context = EntityMenuContext {
            path_exists,
            labels: LookupLabels::from_builder(&ctx.url_builder()),
            max_height: Some(MAX_MENU_HEIGHT),
            ..EntityMenuContext::default()
        };
        let menu = match request.prebuilt {
            Some(menu) => menu,
            None => match &request.entity {
                Some(entity) => EntityMenuBuilder::for_entity(entity, &context).build(),
                None => return Task::none(),
            },
        };
        let from_keyboard = matches!(request.trigger, ContextTrigger::Key(_));
        let popup = PopupRequest::new(
            PopupKind::Entity,
            menu,
            Anchor::Pointer {
                local: request.trigger.anchor_point(),
            },
        )
        .from_keyboard(from_keyboard)
        .restore_focus(request.restore_focus);
        Task::done(popup.into_message())
    }

    /// Runs one menu action.
    pub fn run(
        ctx: &mut AppCtx,
        flow: &mut EntityActionFlow,
        action: EntityAction,
    ) -> Task<Message> {
        match action {
            EntityAction::RevealInFolder(path) => Task::perform(
                ShellActions::reveal_async(path.to_string_lossy().into_owned()),
                Message::EntityActionDone,
            ),
            EntityAction::OpenFolder(path) => Task::perform(
                ShellActions::open_folder_async(path.to_string_lossy().into_owned()),
                Message::EntityActionDone,
            ),
            EntityAction::CopyText { text, label } => {
                ctx.toast(ToastOptions::info(format!("Copied the {label}")));
                iced::clipboard::write(text)
            }
            EntityAction::IpLookup(ip) => {
                let link = ctx.url_builder().ip_lookup(ip);
                Self::open_link(ctx, link)
            }
            EntityAction::HostLookup(host) => {
                let link = ctx.url_builder().whois(&host);
                Self::open_link(ctx, link)
            }
            EntityAction::WebSearch(text) => {
                let link = ctx.url_builder().web_search(&text);
                Self::open_link(ctx, link)
            }
            EntityAction::ViewTimeline(EntityRef::Package { key, .. }) => {
                ctx.navigate_scoped(
                    Route::Installs,
                    RouteScope::InstallsPackage {
                        key,
                        at_unix_ms: None,
                    },
                );
                Task::none()
            }
            EntityAction::ViewTimeline(_) => {
                Self::unavailable(ctx, "The timeline is not available for this item yet");
                Task::none()
            }
            EntityAction::ViewHistory(EntityRef::Hop { ttl, address, .. }) => {
                ctx.navigate_scoped(
                    Route::Reachability,
                    RouteScope::ReachabilityHopHistory { ttl, address },
                );
                Task::none()
            }
            EntityAction::OpenDetails(EntityRef::Hop { ttl, address, .. }) => {
                ctx.navigate_scoped(
                    Route::Reachability,
                    RouteScope::ReachabilityHop { ttl, address },
                );
                Task::none()
            }
            EntityAction::OpenDetails(_) => {
                Self::unavailable(ctx, "Details are not available for this item yet");
                Task::none()
            }
            EntityAction::ViewHistory(_) => {
                Self::unavailable(ctx, "The history is not available for this item yet");
                Task::none()
            }
            EntityAction::OpenEventViewer { channel, record_id } => Task::perform(
                async move {
                    let target =
                        uplink_host::shell_actions::EventViewerTarget::new(channel, record_id);
                    ShellActions::open_event_async(target)
                        .await
                        .map(|()| Outcome::Done)
                },
                Message::EntityActionDone,
            ),
            EntityAction::Privileged(action) => Self::open_privileged(ctx, flow, &action),
        }
    }

    /// Opens the confirmation dialog of a privileged action and refreshes what the service can
    /// do for the next one.
    fn open_privileged(
        ctx: &mut AppCtx,
        flow: &mut EntityActionFlow,
        action: &PrivilegedAction,
    ) -> Task<Message> {
        let Some(target) = EntityTarget::from_entity_ref(action.entity()) else {
            Self::unavailable(ctx, "This action is not available for this item");
            return Task::none();
        };
        let verb = match action {
            PrivilegedAction::KillProcess(_) if flow.actions().is_windows() => {
                EntityVerb::EndProcess(KillMode::Force)
            }
            PrivilegedAction::KillProcess(_) => EntityVerb::EndProcess(KillMode::Graceful),
            PrivilegedAction::StopService(_) => EntityVerb::StopService,
            PrivilegedAction::RestartService(_) => EntityVerb::RestartService,
            PrivilegedAction::DeletePath(_) => EntityVerb::DeletePermanently,
        };
        match flow.open(ctx, target, verb) {
            Ok(task) => Task::batch([
                task.map(Message::EntityFlow),
                flow.actions().refresh().map(Message::EntityFacts),
            ]),
            Err(busy) => {
                Self::unavailable(ctx, &busy.to_string());
                Task::none()
            }
        }
    }

    /// Reports the end of an OS action.
    pub fn finished(ctx: &mut AppCtx, result: Result<Outcome, ShellActionError>) {
        if let Some(toast) = Self::toast_for(&result) {
            ctx.toast(toast);
        }
    }

    /// The toast an action result needs, if any.
    pub fn toast_for(result: &Result<Outcome, ShellActionError>) -> Option<ToastOptions> {
        match result {
            Ok(Outcome::Done) => None,
            Ok(Outcome::OpenedParentOnly) => Some(ToastOptions::info(
                "The file manager could not select the file, so its folder was opened.",
            )),
            Err(error) => Some(
                ToastOptions::error(crate::copy::shell_action_failed(error)).title("Action failed"),
            ),
        }
    }

    fn open_link(
        ctx: &mut AppCtx,
        link: Result<uplink_host::shell_actions::LookupLink, ShellActionError>,
    ) -> Task<Message> {
        match link {
            Ok(link) => Task::perform(
                async move {
                    ShellActions::open_url_async(link.url)
                        .await
                        .map(|()| Outcome::Done)
                },
                Message::EntityActionDone,
            ),
            Err(error) => {
                Self::finished(ctx, Err(error));
                Task::none()
            }
        }
    }

    fn unavailable(ctx: &mut AppCtx, message: &str) {
        ctx.toast(ToastOptions::warning(message));
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::kit::toast::ToastKind;
    use crate::shell::entity_menu::PrivilegedAction;

    fn ctx() -> (tokio::runtime::Runtime, AppCtx) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        (runtime, ctx)
    }

    fn kinds(ctx: &AppCtx) -> Vec<ToastKind> {
        ctx.toasts.options().map(|t| t.kind).collect()
    }

    #[test]
    fn a_failing_action_becomes_an_error_toast() {
        let toast = EntityShell::toast_for(&Err(ShellActionError::Missing)).unwrap();
        assert_eq!(toast.kind, ToastKind::Error);
        assert_eq!(
            toast.message,
            crate::copy::shell_action_failed(&ShellActionError::Missing)
        );
        assert!(EntityShell::toast_for(&Ok(Outcome::Done)).is_none());
        let degraded = EntityShell::toast_for(&Ok(Outcome::OpenedParentOnly)).unwrap();
        assert_eq!(degraded.kind, ToastKind::Info);
    }

    #[test]
    fn an_invalid_provider_toasts_instead_of_opening() {
        let (_rt, mut ctx) = ctx();
        ctx.update_config(|c| {
            c.lookup_providers.search = uplink_core::ProviderChoice::Custom {
                template: "http://nope/{query}".into(),
            }
        });
        let mut flow = flow(&ctx);
        let _ = EntityShell::run(&mut ctx, &mut flow, EntityAction::WebSearch("x".into()));
        assert_eq!(kinds(&ctx), vec![ToastKind::Error]);
    }

    fn flow(ctx: &AppCtx) -> EntityActionFlow {
        EntityActionFlow::new(crate::entity::EntityActions::new(ctx.host.clone()))
    }

    #[test]
    fn a_privileged_action_opens_the_shell_flow_with_the_converted_target() {
        let (_rt, mut ctx) = ctx();
        let mut flow = flow(&ctx);
        let _ = EntityShell::run(
            &mut ctx,
            &mut flow,
            EntityAction::Privileged(PrivilegedAction::DeletePath(EntityRef::File(
                std::env::temp_dir().join("uplink-shell-flow.txt"),
            ))),
        );
        assert!(flow.is_open());
        assert!(ctx.entity_flow_open);
        assert_eq!(flow.verb(), Some(&EntityVerb::DeletePermanently));
        assert!(matches!(flow.target(), Some(EntityTarget::Paths(paths)) if paths.len() == 1));
        assert!(kinds(&ctx).is_empty());
    }

    #[test]
    fn a_service_action_converts_to_a_service_target() {
        let (_rt, mut ctx) = ctx();
        let mut flow = flow(&ctx);
        let service = EntityRef::Service {
            name: "Spooler".into(),
            display: "Print Spooler".into(),
            path: None,
        };
        let _ = EntityShell::run(
            &mut ctx,
            &mut flow,
            EntityAction::Privileged(PrivilegedAction::StopService(service)),
        );
        assert_eq!(flow.verb(), Some(&EntityVerb::StopService));
        assert!(matches!(flow.target(), Some(EntityTarget::Service { .. })));
    }

    #[test]
    fn the_shell_flow_refuses_while_a_page_flow_is_open() {
        let (_rt, mut ctx) = ctx();
        ctx.entity_flow_open = true;
        let mut flow = flow(&ctx);
        let _ = EntityShell::run(
            &mut ctx,
            &mut flow,
            EntityAction::Privileged(PrivilegedAction::DeletePath(EntityRef::File(
                std::env::temp_dir().join("x"),
            ))),
        );
        assert!(!flow.is_open());
        let toast = ctx.toasts.options().next().unwrap();
        assert_eq!(toast.message, crate::entity::messages::FINISH_OPEN_ACTION);
    }

    #[test]
    fn a_package_timeline_routes_to_software() {
        let (_rt, mut ctx) = ctx();
        let mut flow = flow(&ctx);
        let _ = EntityShell::run(
            &mut ctx,
            &mut flow,
            EntityAction::ViewTimeline(EntityRef::Package {
                key: "k".into(),
                name: "n".into(),
            }),
        );
        assert!(kinds(&ctx).is_empty());
    }
}
