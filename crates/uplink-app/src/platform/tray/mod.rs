//! Platform integration: tray icon, menu and unread badge.
//!
//! The tray is created once the first window exists, or before any window on native Wayland, where
//! a start that stays in the tray opens none. Click and menu callbacks arrive on
//! arbitrary threads and reach [`update`] through the bridge. The unread count comes from
//! `ctx.sidebar.events_unread`, so whichever feature owns that slot also drives the badge;
//! [`State::set_unread`] overrides it for manual checks.

mod badge;
mod bridge;
mod handle;
mod menu;
#[cfg(not(windows))]
mod sni;
mod stats;

use std::time::Duration;

use iced::{window, Subscription, Task};
use uplink_core::flatpak::Flatpak;
use uplink_host::hostlog::HostLog;
use uplink_host::startup::{dispatch_tray_click, effective_close_to_tray, TrayClickAction};

use self::bridge::{ids, Bridge, BridgeEvent};
use self::handle::TrayHandle;
use self::menu::{MenuInputs, WidgetsState};
use self::stats::{collector_counts, ConnState};
use crate::config::ClickTarget;
use crate::features::events::unread::UnreadWatch;
use crate::features::Route;
use crate::platform::wayland_activation::ActivationToken;
use crate::shell::ctx::AppCtx;
use crate::shell::popup::{Anchor, PopupKind, PopupRequest};
use crate::shell::routing::click_navigation;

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
}

#[cfg(test)]
impl Message {
    /// A released left click on the icon, with the token the desktop sent along.
    pub(crate) fn left_click(token: Option<ActivationToken>) -> Self {
        use crate::shell::popup::{ScreenPoint, ScreenRect};
        use uplink_host::startup::{TrayButton, TrayButtonState};
        Self::Bridge(BridgeEvent::Click {
            button: TrayButton::Left,
            state: TrayButtonState::Up,
            position: ScreenPoint::rounded(0.0, 0.0),
            rect: ScreenRect::rounded(0.0, 0.0, 0, 0),
            token,
        })
    }
}

/// Runs once after the shell context exists.
pub fn init(_ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    Task::none()
}

pub fn subscription(ctx: &AppCtx) -> Subscription<Message> {
    // The timer only retries creating the icon; once it exists, `refresh` keeps it in step after
    // every shell update without waking an idle app.
    let retrying = matches!(ctx.tray.phase, Phase::Pending);
    Subscription::batch([
        Bridge::subscription().map(Message::Bridge),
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
        Message::WindowOpened | Message::Sync => {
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
            token,
        }) => match dispatch_tray_click(button, state, ctx.main_visible) {
            TrayClickAction::ShowAndFocus => Task::batch(
                click_messages(ctx.ui.click_target, ctx.route, token)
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
        Message::Bridge(BridgeEvent::Menu { id, token }) => on_menu(&id, token, ctx),
        #[cfg(not(windows))]
        Message::Bridge(BridgeEvent::Lost(reason)) => on_lost(&reason, ctx),
    }
}

/// Gives up the tray and brings back a window that only the tray could have shown.
#[cfg(not(windows))]
fn on_lost(reason: &str, ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    HostLog::record(format_args!(
        "tray: icon lost ({reason}) - close-to-tray stays disabled"
    ));
    ctx.tray.phase = Phase::Unavailable;
    ctx.startup.set_tray_created(false);
    if ctx.main_visible {
        Task::none()
    } else {
        Task::done(crate::shell::Message::ShowMain)
    }
}

/// Messages a left click sends: reveal the main window, then show the configured view.
fn click_messages(
    target: ClickTarget,
    current: Route,
    token: Option<ActivationToken>,
) -> [crate::shell::Message; 2] {
    [
        crate::shell::Message::show_main(token),
        click_navigation(target, current),
    ]
}

fn on_menu(
    id: &str,
    token: Option<ActivationToken>,
    ctx: &mut AppCtx,
) -> Task<crate::shell::Message> {
    match id {
        ids::SHOW => Task::done(crate::shell::Message::show_main(token)),
        ids::HIDE => Task::done(crate::shell::Message::HideMain),
        ids::EVENTS => Task::batch([
            Task::done(crate::shell::Message::show_main(token)),
            Task::done(crate::shell::Message::NavigateFresh(Route::Events)),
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
        native => menu::native_action(native, &menu_inputs(ctx))
            .map_or_else(Task::none, |action| Task::done(with_token(action, token))),
    }
}

/// Hands the token of a click on a native menu row to the action behind the row.
fn with_token(
    action: crate::shell::Message,
    token: Option<ActivationToken>,
) -> crate::shell::Message {
    match action {
        crate::shell::Message::ShowMain => crate::shell::Message::show_main(token),
        crate::shell::Message::Tray(Message::Bridge(BridgeEvent::Menu { id, .. })) => {
            crate::shell::Message::Tray(Message::Bridge(BridgeEvent::Menu { id, token }))
        }
        other => other,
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
        sandboxed: Flatpak::is_active(),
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
    ctx.tray.phase = match TrayHandle::create(unread(ctx), &palette, ctx.ui.tray_badge_colours) {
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
    let colours = ctx.ui.tray_badge_colours;
    #[cfg(not(windows))]
    let inputs = menu_inputs(ctx);
    if let Phase::Created(handle) = &mut ctx.tray.phase {
        if let Err(err) = handle.render(count, &palette, colours) {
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
            let [show, navigate] = click_messages(target, current, None);
            assert!(matches!(show, Shell::ShowMain));
            if target == ClickTarget::LastView {
                assert!(matches!(navigate, Shell::Navigate(r) if r == expected));
            } else {
                assert!(matches!(navigate, Shell::NavigateFresh(r) if r == expected));
            }
        }
    }

    #[test]
    fn the_token_of_a_click_travels_with_its_request() {
        let token = ActivationToken::new("kwin-7".to_owned());
        let [show, _] = click_messages(ClickTarget::LastView, Route::About, token.clone());
        assert!(matches!(show, Shell::ShowMainWithToken(sent) if Some(&sent) == token.as_ref()));

        let inputs = MenuInputs {
            conn: ConnState::Connected,
            sandboxed: false,
            collectors_total: 0,
            collectors_degraded: 0,
            unread: 0,
            widgets: WidgetsState::None,
            click_through: false,
        };
        let row = |index| menu::native_action(&format!("entry:{index}"), &inputs).unwrap();
        assert!(matches!(
            with_token(row(1), token.clone()),
            Shell::ShowMainWithToken(sent) if Some(&sent) == token.as_ref()
        ));
        assert!(matches!(
            with_token(row(3), token.clone()),
            Shell::Tray(Message::Bridge(BridgeEvent::Menu { id, token: sent }))
                if id == ids::EVENTS && sent == token
        ));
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

    #[cfg(not(windows))]
    #[test]
    fn a_lost_tray_brings_a_hidden_window_back() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        for (visible, asks_for_window) in [(false, true), (true, false)] {
            ctx.main_visible = visible;
            ctx.startup.set_tray_created(true);
            let lost = Message::Bridge(BridgeEvent::Lost("no reply".to_owned()));
            assert_eq!(update(lost, &mut ctx).units() > 0, asks_for_window);
            assert!(matches!(ctx.tray.phase, Phase::Unavailable));
            assert!(!ctx.startup.tray_created());
        }
    }

    #[test]
    fn without_a_tray_close_to_tray_is_disabled() {
        let state = State::default();
        assert!(!state.created());
        assert!(!state.effective_close_to_tray(true));
    }
}
