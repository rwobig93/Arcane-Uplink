//! Platform integration: tray icon, menu and unread badge.
//!
//! The tray is created once the first window exists. Click and menu callbacks arrive on
//! arbitrary threads and reach [`update`] through the bridge. The unread count comes from
//! `ctx.sidebar.events_unread`, so whichever feature owns that slot also drives the badge;
//! [`State::set_unread`] overrides it for manual checks.

mod badge;
mod bridge;
mod handle;
mod menu;
mod stats;

use std::time::Duration;

use iced::{window, Subscription, Task};
use uplink_host::hostlog::HostLog;
use uplink_host::startup::{dispatch_tray_click, effective_close_to_tray, TrayClickAction};

use self::bridge::{ids, Bridge, BridgeEvent};
use self::handle::TrayHandle;
use self::menu::{MenuInputs, WidgetsState};
use self::stats::{collector_counts, ConnState};
use crate::config::ClickTarget;
use crate::features::events::unread::{UnreadWatch, UNREAD_OWNER};
use crate::features::Route;
use crate::shell::ctx::AppCtx;
use crate::shell::pillar::PillarEvent;
use crate::shell::popup::{Anchor, PopupKind, PopupRequest};
use crate::shell::routing::click_route;

/// How often the icon and menu are reconciled with the application state.
const SYNC_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
enum Phase {
    /// Waiting for the first window.
    #[default]
    Pending,
    Created(TrayHandle),
    /// Creation failed or the platform has no tray host; the app stays usable without one.
    Unavailable,
}

/// Owned state, stored in `AppCtx`.
#[derive(Default)]
pub struct State {
    phase: Phase,
    unread_override: Option<u32>,
    widgets_hidden: bool,
    unread_watch: UnreadWatch,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("created", &self.created())
            .field("widgets_hidden", &self.widgets_hidden)
            .finish_non_exhaustive()
    }
}

impl State {
    /// Whether a tray icon was created this launch.
    pub fn created(&self) -> bool {
        matches!(self.phase, Phase::Created(_))
    }

    /// Close-to-tray as it may actually be applied: never while no tray exists, so the only
    /// window cannot be hidden with no way back.
    pub fn effective_close_to_tray(&self, requested: bool) -> bool {
        effective_close_to_tray(requested, self.created())
    }

    /// Forces the badge count regardless of `ctx.sidebar.events_unread`.
    pub fn set_unread(&mut self, count: u32) {
        self.unread_override = Some(count);
    }

    /// Hands the badge back to `ctx.sidebar.events_unread`.
    pub fn clear_unread_override(&mut self) {
        self.unread_override = None;
    }

    pub(crate) fn unread_watch(&self) -> &UnreadWatch {
        &self.unread_watch
    }

    pub(crate) fn unread_watch_mut(&mut self) -> &mut UnreadWatch {
        &mut self.unread_watch
    }

    /// Whether the user chose to hide widget windows from the tray menu.
    pub fn widgets_hidden(&self) -> bool {
        self.widgets_hidden
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Bridge(BridgeEvent),
    WindowOpened,
    Sync,
    Pillar(PillarEvent),
}

/// Runs once after the shell context exists.
pub fn init(ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    UnreadWatch::ensure_subscribed(ctx);
    Task::none()
}

pub fn subscription(ctx: &AppCtx) -> Subscription<Message> {
    // The timer only retries what failed so far; once the tray exists and the unread stream is
    // open, `refresh` keeps it in step after every shell update without waking an idle app.
    let retrying =
        matches!(ctx.tray.phase, Phase::Pending) || !ctx.tray.unread_watch().is_subscribed();
    Subscription::batch([
        Bridge::subscription().map(Message::Bridge),
        ctx.pillars
            .subscription_for(UNREAD_OWNER)
            .map(Message::Pillar),
        window::open_events().map(|_| Message::WindowOpened),
        if retrying {
            iced::time::every(SYNC_INTERVAL).map(|_| Message::Sync)
        } else {
            Subscription::none()
        },
    ])
}

/// Brings the icon and quick stats in line with the application state; cheap when unchanged.
pub fn refresh(ctx: &mut AppCtx) {
    UnreadWatch::reconcile(ctx);
    sync(ctx);
}

pub fn update(message: Message, ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    match message {
        Message::Pillar(event) => {
            if ctx.tray.unread_watch.owns(event.subscription) {
                UnreadWatch::apply(&event.data, ctx);
            }
            Task::none()
        }
        Message::WindowOpened | Message::Sync => {
            UnreadWatch::ensure_subscribed(ctx);
            UnreadWatch::reconcile(ctx);
            ensure_created(ctx);
            sync(ctx);
            Task::none()
        }
        Message::Bridge(BridgeEvent::Click {
            button,
            state,
            position,
            rect,
        }) => match dispatch_tray_click(button, state, ctx.main_visible) {
            TrayClickAction::ShowAndFocus => Task::batch(
                click_messages(ctx.ui.click_target, ctx.route)
                    .into_iter()
                    .map(Task::done),
            ),
            TrayClickAction::ShowMenu => {
                let menu = menu::model(&menu_inputs(ctx));
                let anchor = Anchor::Screen {
                    point: position,
                    avoid: Some(rect),
                };
                Task::done(PopupRequest::new(PopupKind::Tray, menu, anchor).into_message())
            }
            TrayClickAction::Delegate => Task::none(),
        },
        Message::Bridge(BridgeEvent::Menu(id)) => on_menu(&id, ctx),
    }
}

/// Messages a left click sends: reveal the main window, then show the configured view.
fn click_messages(target: ClickTarget, current: Route) -> [crate::shell::Message; 2] {
    [
        crate::shell::Message::ShowMain,
        crate::shell::Message::Navigate(click_route(target, current)),
    ]
}

fn on_menu(id: &str, ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    match id {
        ids::SHOW => Task::done(crate::shell::Message::ShowMain),
        ids::HIDE => Task::done(crate::shell::Message::HideMain),
        ids::EVENTS => Task::batch([
            Task::done(crate::shell::Message::ShowMain),
            Task::done(crate::shell::Message::Navigate(Route::Events)),
        ]),
        ids::WIDGETS_TOGGLE => {
            ctx.tray.widgets_hidden = !ctx.tray.widgets_hidden;
            Task::none()
        }
        ids::QUIT => {
            HostLog::record(format_args!("exit: tray menu 'Quit'"));
            ctx.config.flush();
            iced::exit()
        }
        native => {
            menu::native_action(native, &menu_inputs(ctx)).map_or_else(Task::none, Task::done)
        }
    }
}

/// Everything the menu text depends on, read from the application state.
fn menu_inputs(ctx: &AppCtx) -> MenuInputs {
    let (total, degraded) = collector_counts(ctx.agent.as_ref());
    let widgets = if ctx.widgets.manager().overview().widgets.is_empty() {
        WidgetsState::None
    } else if ctx.tray.widgets_hidden {
        WidgetsState::Hidden
    } else {
        WidgetsState::Shown
    };
    MenuInputs {
        conn: ConnState::of(&ctx.connection),
        collectors_total: total,
        collectors_degraded: degraded,
        unread: unread(ctx),
        widgets,
        click_through: ctx.widgets.manager().any_click_through(),
    }
}

fn unread(ctx: &AppCtx) -> u32 {
    ctx.tray
        .unread_override
        .unwrap_or(ctx.sidebar.events_unread)
}

/// Creates the tray if that has not been attempted yet and tells the startup logic whether it
/// exists. The first window calls this before the startup plan is computed.
pub fn ensure_created(ctx: &mut AppCtx) {
    if !matches!(ctx.tray.phase, Phase::Pending) {
        return;
    }
    let palette = ctx.palette();
    ctx.tray.phase = match TrayHandle::create(unread(ctx), &palette) {
        Ok(handle) => {
            HostLog::record(format_args!("tray: icon created"));
            Phase::Created(handle)
        }
        Err(err) => {
            HostLog::record(format_args!(
                "tray: icon creation failed ({err}) - close-to-tray stays disabled"
            ));
            Phase::Unavailable
        }
    };
    ctx.startup.set_tray_created(ctx.tray.created());
}

/// Brings the icon badge and native menu in line with the application state.
fn sync(ctx: &mut AppCtx) {
    if !ctx.tray.created() {
        return;
    }
    let count = unread(ctx);
    // The settled palette, so a theme cross-fade does not rebuild the icon every frame.
    let palette = ctx.theme.spec().palette;
    #[cfg(not(windows))]
    let inputs = menu_inputs(ctx);
    if let Phase::Created(handle) = &mut ctx.tray.phase {
        if let Err(err) = handle.render(count, &palette) {
            if let Some(held_back) = handle.note_failure(std::time::Instant::now()) {
                HostLog::record(format_args!(
                    "tray: icon update failed ({err}); {held_back} earlier failures not logged"
                ));
            }
        }
        #[cfg(not(windows))]
        handle.set_menu(inputs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::Message as Shell;

    #[test]
    fn click_targets_map_to_their_routes() {
        let cases = [
            (ClickTarget::Events, Route::About, Route::Events),
            (ClickTarget::Overview, Route::About, Route::Overview),
            (ClickTarget::Alerts, Route::About, Route::Alerts),
            (ClickTarget::LastView, Route::Network, Route::Network),
        ];
        for (target, current, expected) in cases {
            let [show, navigate] = click_messages(target, current);
            assert!(matches!(show, Shell::ShowMain));
            assert!(matches!(navigate, Shell::Navigate(r) if r == expected));
        }
    }

    #[test]
    fn a_left_release_shows_the_window_and_a_right_release_opens_the_menu() {
        use uplink_host::startup::{TrayButton, TrayButtonState};
        assert_eq!(
            dispatch_tray_click(TrayButton::Left, TrayButtonState::Up, false),
            TrayClickAction::ShowAndFocus
        );
        assert_eq!(
            dispatch_tray_click(TrayButton::Right, TrayButtonState::Up, false),
            TrayClickAction::ShowMenu
        );
    }

    #[test]
    fn startup_learns_that_no_tray_exists_when_creation_is_unavailable() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.startup.set_tray_created(true);
        ctx.tray.phase = Phase::Unavailable;
        ctx.startup.set_tray_created(ctx.tray.created());
        assert!(!ctx.startup.tray_created());
        // Already attempted, so no second creation and no change.
        ensure_created(&mut ctx);
        assert!(!ctx.startup.tray_created());
    }

    #[test]
    fn without_a_tray_close_to_tray_is_disabled() {
        let state = State::default();
        assert!(!state.created());
        assert!(!state.effective_close_to_tray(true));
    }
}
